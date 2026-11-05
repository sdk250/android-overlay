//! 扫描 libgui.so 的导出符号，确定怎么调用它的私有接口
//!
//! 不同系统版本的 createSurface 签名不同，但 C++ 符号名里编码了完整的参数类型，所以可以运行时读出来，
//! 不用给每个版本写一份。这里只接受完全认识的形状：符号名说明不了语义，遇到没见过的类型就报错，不去猜。

use crate::error::{ Error, Result };


const MODULE: &str = "GuiSymbols";

const CREATE_SURFACE_PREFIX: &str = "_ZN7android21SurfaceComposerClient13createSurfaceE";
pub(crate) const CLIENT_CTOR: &str = "_ZN7android21SurfaceComposerClientC1Ev";
pub(crate) const SET_LAYER: &str = "_ZN7android21SurfaceComposerClient11Transaction8setLayerERKNS_2spINS_14SurfaceControlEEEi";
pub(crate) const SHOW: &str = "_ZN7android21SurfaceComposerClient11Transaction4showERKNS_2spINS_14SurfaceControlEEE";
/// Android 12 起才需要，也只认 bool 参数的版本：别的版本可能是枚举，取值含义不同
const SET_TRUSTED: &str = "_ZN7android21SurfaceComposerClient11Transaction17setTrustedOverlayERKNS_2spINS_14SurfaceControlEEEb";
const GET_SURFACE: [&str; 2] = [
    "_ZN7android14SurfaceControl10getSurfaceEv",
    "_ZNK7android14SurfaceControl10getSurfaceEv",
];
const METADATA_CTOR: [&str; 2] = [
    "_ZN7android3gui13LayerMetadataC1Ev",
    "_ZN7android13LayerMetadataC1Ev",
];


/// createSurface 的 parent 参数怎么传。值都是“没有父图层”
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Parent {
    /// `SurfaceControl*`：传空指针
    RawPointer = 0,
    /// `const sp<...>&`：传一个指向空 sp 的指针
    SpReference = 1,
}


/// 扫描得到的结果：要用哪些符号
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub create_surface: String,
    pub parent: Parent,
    pub metadata_ctor: &'static str,
    pub get_surface: &'static str,
    /// 没有时图层不是可信覆盖层，Android 12 起触摸可能穿不过去
    pub set_trusted: Option<&'static str>,
}


/// 读 ELF 文件的 .dynsym，返回其中定义的所有函数名
pub(crate) fn exported_functions(elf: &[u8]) -> Option<Vec<String>> {
    const SHT_DYNSYM: u32 = 11;
    const STT_FUNC: u8 = 2;
    const SYM_SIZE: usize = 24;

    let u16_at = |off: usize| Some(u16::from_le_bytes(elf.get(off..off + 2)?.try_into().ok()?));
    let u32_at = |off: usize| Some(u32::from_le_bytes(elf.get(off..off + 4)?.try_into().ok()?));
    let u64_at = |off: usize| Some(u64::from_le_bytes(elf.get(off..off + 8)?.try_into().ok()?));

    // 只支持 64 位小端
    if elf.get(..6)? != [0x7F, b'E', b'L', b'F', 2, 1] { return None; }
    let shoff = u64_at(0x28)? as usize;
    let shentsize = u16_at(0x3A)? as usize;
    let shnum = u16_at(0x3C)? as usize;
    let section = |i: usize| shoff.checked_add(i.checked_mul(shentsize)?);

    let dynsym = (0..shnum).find_map(|i| {
        let sh = section(i)?;
        (u32_at(sh + 4)? == SHT_DYNSYM).then_some(sh)
    })?;
    let (sym_off, sym_size) = (u64_at(dynsym + 0x18)? as usize, u64_at(dynsym + 0x20)? as usize);
    let strtab = section(u32_at(dynsym + 0x28)? as usize)?;
    let (str_off, str_size) = (u64_at(strtab + 0x18)? as usize, u64_at(strtab + 0x20)? as usize);
    let strings = elf.get(str_off..str_off.checked_add(str_size)?)?;

    let mut names = Vec::new();
    for sym in elf.get(sym_off..sym_off.checked_add(sym_size)?)?.chunks_exact(SYM_SIZE) {
        let is_func = sym[4] & 0xF == STT_FUNC;
        let defined = u16::from_le_bytes([sym[6], sym[7]]) != 0;
        if !is_func || !defined { continue; }
        let name_off = u32::from_le_bytes(sym[0..4].try_into().ok()?) as usize;
        let name = strings.get(name_off..)?.split(|&b| b == 0).next()?;
        names.push(String::from_utf8_lossy(name).into_owned());
    }
    Some(names)
}


/// 解析 createSurface 符号名里的参数列表（前缀之后的部分）
///
/// 要求的形状：name, w, h, format, flags, parent, metadata, [outTransformHint]。这几个位置上
/// 参数的传法都一样（AArch64 上都是一个整数寄存器或栈槽），只有 parent 的含义不同。
/// metadata 按值传时，它不能平凡拷贝，按 Itanium C++ ABI 传的也是地址，所以和引用没有区别
fn parse_create_surface(params: &str) -> Option<Parent> {
    let rest = params.strip_prefix("RKNS_7String8E")?.strip_prefix("jj")?.strip_prefix('i')?;
    let rest = rest.strip_prefix('i').or_else(|| rest.strip_prefix('j'))?;

    let (rest, parent) = if let Some(r) = rest.strip_prefix("PNS_14SurfaceControlE") {
        (r, Parent::RawPointer)
    } else if let Some(r) = rest.strip_prefix("RKNS_2spINS_7IBinderEEE") {
        (r, Parent::SpReference)
    } else {
        return None;
    };

    let rest = ["RKNS_3gui13LayerMetadataE", "NS_3gui13LayerMetadataE", "RKNS_13LayerMetadataE", "NS_13LayerMetadataE"]
        .iter()
        .find_map(|m| rest.strip_prefix(m))?;
    matches!(rest, "" | "Pj").then_some(parent)
}


/// 从导出的函数名里确定调用方式。缺少必需的符号、或者 createSurface 不认识时返回错误
pub(crate) fn plan<S: AsRef<str>>(names: &[S]) -> Result<Plan> {
    let has = |name: &str| names.iter().any(|n| n.as_ref() == name);
    let need = |name: &'static str| {
        if has(name) { Ok(name) } else { Err(Error(MODULE, format!("libgui has no {name}").into())) }
    };
    need(CLIENT_CTOR)?;
    need(SET_LAYER)?;
    need(SHOW)?;

    let candidates: Vec<&str> = names.iter()
        .map(|n| n.as_ref())
        .filter(|n| n.starts_with(CREATE_SURFACE_PREFIX))
        .collect();
    let mut known = candidates.iter().filter_map(|n| {
        parse_create_surface(&n[CREATE_SURFACE_PREFIX.len()..]).map(|parent| (*n, parent))
    });
    let (create_surface, parent) = known.next().ok_or_else(|| {
        Error(MODULE, format!("no createSurface with a known signature among {candidates:?}").into())
    })?;
    if known.next().is_some() {
        return Err(Error(MODULE, format!("more than one known createSurface among {candidates:?}").into()));
    }

    let one_of = |list: [&'static str; 2]| {
        list.into_iter().find(|n| has(n)).ok_or_else(|| Error(MODULE, format!("libgui has none of {list:?}").into()))
    };
    Ok(Plan {
        create_surface: create_surface.to_owned(),
        parent,
        metadata_ctor: one_of(METADATA_CTOR)?,
        get_surface: one_of(GET_SURFACE)?,
        set_trusted: has(SET_TRUSTED).then_some(SET_TRUSTED),
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    // 这几个是从真实设备的 libgui.so 里读出来的
    const SDK36: &str = "_ZN7android21SurfaceComposerClient13createSurfaceERKNS_7String8EjjiiRKNS_2spINS_7IBinderEEENS_3gui13LayerMetadataEPj";
    const SDK33: &str = "_ZN7android21SurfaceComposerClient13createSurfaceERKNS_7String8EjjijRKNS_2spINS_7IBinderEEENS_13LayerMetadataEPj";
    const SDK37: &str = "_ZN7android21SurfaceComposerClient13createSurfaceERKNS_7String8EjjiiRKNS_2spINS_7IBinderEEERKNS_3gui13LayerMetadataEPj";
    const SDK29: &str = "_ZN7android21SurfaceComposerClient13createSurfaceERKNS_7String8EjjijPNS_14SurfaceControlENS_13LayerMetadataE";

    fn names(create: &str) -> Vec<String> {
        [create, CLIENT_CTOR, SET_LAYER, SHOW, GET_SURFACE[0], METADATA_CTOR[0]].map(str::to_owned).to_vec()
    }

    #[test]
    fn real_signatures() {
        assert_eq!(parse_create_surface(&SDK37[CREATE_SURFACE_PREFIX.len()..]), Some(Parent::SpReference));
        assert_eq!(parse_create_surface(&SDK36[CREATE_SURFACE_PREFIX.len()..]), Some(Parent::SpReference));
        assert_eq!(parse_create_surface(&SDK33[CREATE_SURFACE_PREFIX.len()..]), Some(Parent::SpReference));
        assert_eq!(parse_create_surface(&SDK29[CREATE_SURFACE_PREFIX.len()..]), Some(Parent::RawPointer));
    }

    #[test]
    fn unknown_types_are_rejected() {
        for params in [
            "",
            "RKNS_7String8EjjiiRKNS_2spINS_7IBinderEEE",                          // 没有 metadata
            "RKNS_7String8EjjiiRKNS_2spINS_7IBinderEEERKNS_3gui13LayerMetadataEPi", // 多余参数的类型不对
            "RKNS_7String8EjjiiRKNS_2spINS_7IBinderEEERKNS_3gui13LayerMetadataEPjb", // 多一个参数
            "RKNS_7String8EjjiiPvNS_13LayerMetadataE",                            // parent 类型不认识
            "RKNS_7String8EjjfiPNS_14SurfaceControlENS_13LayerMetadataE",         // format 类型不对
        ] {
            assert_eq!(parse_create_surface(params), None, "{params}");
        }
    }

    #[test]
    fn plan_picks_the_known_overload() {
        let mut list = names(SDK29);
        list.push(format!("{CREATE_SURFACE_PREFIX}Pv"));
        let plan = plan(&list).unwrap();
        assert_eq!(plan.create_surface, SDK29);
        assert_eq!(plan.parent, Parent::RawPointer);
        assert_eq!(plan.set_trusted, None);
    }

    #[test]
    fn plan_refuses_ambiguity_and_unknowns() {
        let mut both = names(SDK29);
        both.push(SDK37.to_owned());
        assert!(plan(&both).is_err());
        assert!(plan(&names(&format!("{CREATE_SURFACE_PREFIX}Pv"))).is_err());
    }

    #[test]
    fn plan_requires_the_other_symbols() {
        let list: Vec<String> = names(SDK37).into_iter().filter(|n| n != SHOW).collect();
        assert!(plan(&list).is_err());
    }

    /// 拼一个最小的 ELF：一个节头表，里面是 空节、.dynstr、.dynsym
    fn tiny_elf() -> Vec<u8> {
        let strtab = b"\0exported\0imported\0data\0";
        let sym = |name: u32, info: u8, shndx: u16| {
            let mut s = name.to_le_bytes().to_vec();
            s.extend([info, 0]);
            s.extend(shndx.to_le_bytes());
            s.extend([0; 16]);
            s
        };
        let mut syms = sym(0, 0, 0);
        syms.extend(sym(1, 0x12, 5));   // 定义的函数
        syms.extend(sym(10, 0x12, 0));  // 未定义的函数
        syms.extend(sym(19, 0x11, 5));  // 定义的数据

        let (str_off, sym_off) = (0x40u64, 0x40 + strtab.len() as u64);
        let shoff = sym_off + syms.len() as u64;
        let mut elf = vec![0u8; 0x40];
        elf[..6].copy_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1]);
        elf[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
        elf[0x3A..0x3C].copy_from_slice(&64u16.to_le_bytes());
        elf[0x3C..0x3E].copy_from_slice(&3u16.to_le_bytes());
        elf.extend(strtab);
        elf.extend(&syms);

        let header = |ty: u32, off: u64, size: u64, link: u32| {
            let mut h = vec![0u8; 64];
            h[4..8].copy_from_slice(&ty.to_le_bytes());
            h[0x18..0x20].copy_from_slice(&off.to_le_bytes());
            h[0x20..0x28].copy_from_slice(&size.to_le_bytes());
            h[0x28..0x2C].copy_from_slice(&link.to_le_bytes());
            h
        };
        elf.extend(header(0, 0, 0, 0));
        elf.extend(header(3, str_off, strtab.len() as u64, 0));
        elf.extend(header(11, sym_off, syms.len() as u64, 1));
        elf
    }

    #[test]
    fn reads_defined_functions_only() {
        assert_eq!(exported_functions(&tiny_elf()), Some(vec!["exported".to_owned()]));
    }

    #[test]
    fn malformed_elf_does_not_panic() {
        assert_eq!(exported_functions(b""), None);
        assert_eq!(exported_functions(b"not an elf file"), None);
        let elf = tiny_elf();
        for len in 0..elf.len() {
            let _ = exported_functions(&elf[..len]);
        }
    }

    /// 离线检查一个从设备上拉下来的 libgui.so：
    /// GUI_SO=/path/libgui.so cargo test --lib offline -- --ignored --nocapture
    #[test]
    #[ignore]
    fn offline_check() {
        let path = std::env::var("GUI_SO").unwrap();
        let names = exported_functions(&std::fs::read(path).unwrap()).unwrap();
        println!("{} functions\n{:#?}", names.len(), plan(&names));
    }
}
