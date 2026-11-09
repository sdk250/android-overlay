// overlay.cpp：在 SurfaceFlinger 的最顶层创建一个透明、触摸穿透的图层，返回它的 ANativeWindow*
//
// 依赖 libgui 的私有接口。用哪些符号由 src/gui_symbols.rs 扫描 libgui.so 决定，这里只负责调用：
//   - 这部分放在 C++ 里，是因为 sp<T> 的返回值要通过 x8 传递（见 Sp），Rust 表达不了；
//   - AArch64 上，C++ 成员函数就是“第一个参数是 this”的普通函数；
//   - 对象的真实大小未知，一律用一块“足够大”的清零内存代替，再调用它自己的构造函数；
//   - 和 libgui 之间基本只传指针和整数（libgui 用的是系统 libc++，我们用的是 NDK 的）。
//     唯一的例外是 getPhysicalDisplayIds 返回的 std::vector，见 overlay_display_size。
#include <android/native_window.h>

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>

namespace {

// android::sp<T> 在内存里只有一个指针。
//
// 写出非平凡的拷贝构造和析构，是为了让编译器把它当成“不能放进寄存器返回”的类型：
// 按 Itanium C++ ABI，这种类型的返回值由调用方分配内存，地址通过 x8 传入——和真正的 sp<T> 一致。
// 如果写成平凡的 struct，编译器会期望返回值在 x0 里，就和 libgui 对不上了。
//
// 析构故意什么都不做：图层要一直活到进程结束，不需要减引用计数。
struct Sp {
    void* ptr = nullptr;
    Sp() = default;
    Sp(const Sp& o) : ptr(o.ptr) {}
    ~Sp() {}
};

// 为大小未知的 C++ 对象分配内存。宁大勿小：分配多了只是浪费，分配少了会踩坏堆
void* blob(size_t n) { return calloc(1, n); }

// SurfaceFlinger 的像素格式枚举：PIXEL_FORMAT_RGBA_8888
constexpr int32_t kPixelFormatRgba8888 = 1;

// ANativeWindow 结构体开头的魔数 '_wnd'（ANDROID_NATIVE_WINDOW_MAGIC）
constexpr uint32_t kWindowMagic = ('_' << 24) | ('w' << 16) | ('n' << 8) | 'd';

using Ctor = void (*)(void* self);
using String8Ctor = void (*)(void* self, const char* s);
using IncStrong = void (*)(const void* self, const void* id);
// 所有已知版本的 createSurface，前 8 个参数的位置都相同，放在 x0~x7；第 9 个 outTransformHint 放在栈上。
// 没有第 9 个参数的版本不会去读它，调用方多传一个是安全的（AArch64 上由调用方清理栈）
using CreateSurface = Sp (*)(void* self, const void* name, uint32_t w, uint32_t h, int32_t format,
                             uint32_t flags, const void* parent, const void* metadata,
                             uint32_t* outTransformHint);
// Transaction 的 setXxx 都返回 Transaction&，我们不用返回值
using SetLayer = void* (*)(void* self, const Sp* sc, int32_t z);
using Show = void* (*)(void* self, const Sp* sc);
using SetTrusted = void* (*)(void* self, const Sp* sc, bool trusted);
using GetSurface = Sp (*)(void* self);
// NDK 公开 API（SDK 29 起）。ASurfaceTransaction 就是 Transaction* 强转来的，所以可以直接传给上面的 setXxx。
// 这样不用依赖 Transaction 的构造函数（SDK 29 上没有导出）和 apply 的签名（各版本不同）
using TransactionCreate = void* (*)();
using TransactionApply = void (*)(void* tx);

}  // namespace

// 和 src/window.rs 的 OverlaySymbols 一一对应
struct OverlaySymbols {
    uint32_t parent_is_sp;
    void* client_ctor;
    void* create_surface;
    void* metadata_ctor;
    void* set_layer;
    void* show;
    void* set_trusted;  // 可以为空
    void* get_surface;
    void* string8_ctor;
    void* inc_strong;
    void* transaction_create;
    void* transaction_apply;
};

// 和 src/display.rs 的 DisplaySymbols 一一对应
struct DisplaySymbols {
    void* physical_ids;
    void* physical_token;
    void* display_state;
    void* display_info;
};

// 查询第一个物理屏幕（内置屏）的状态，写入 out[0] 宽、out[1] 高、out[2] 旋转（0~3，每级 90°）。
// 这里不检查值是否合理，由调用方负责
extern "C" bool overlay_display_size(const DisplaySymbols* s, uint32_t* out) {
    // std::vector<PhysicalDisplayId> 的元素是一个 uint64_t。这是唯一跨库传递的 std 类型：
    // 系统的 libc++ 和 NDK 的布局相同，都是 3 个指针，也同样要通过 x8 返回（见 Sp）。
    // 内存是系统的 libc++ 分配的，不归我们释放。屏幕状态会被反复查询，所以 token 只取一次，这点泄漏也只有一次
    struct IdList {
        uint64_t* begin = nullptr;
        uint64_t* end = nullptr;
        uint64_t* capacity = nullptr;
        IdList() = default;
        IdList(const IdList& o) : begin(o.begin), end(o.end), capacity(o.capacity) {}
        ~IdList() {}
    };
    using PhysicalIds = IdList (*)();
    using PhysicalToken = Sp (*)(uint64_t id);
    using QueryDisplay = int32_t (*)(const Sp* token, void* out);

    // 触摸线程和屏幕监视线程都会调用这里，所以用原子变量。两个线程同时第一次进来时只是多泄漏一次，拿到的是同一个 token。
    // 不要写成函数内 static：它要用 C++ 运行时的 __cxa_guard_*，程序会因此依赖 libc++_shared.so
    static std::atomic<void*> cached{nullptr};
    Sp token;
    token.ptr = cached.load();
    if (!token.ptr) {
        IdList ids = reinterpret_cast<PhysicalIds>(s->physical_ids)();
        if (ids.begin == ids.end) {
            fprintf(stderr, "[overlay] 没有物理屏幕\n");
            return false;
        }
        Sp found = reinterpret_cast<PhysicalToken>(s->physical_token)(*ids.begin);
        if (!found.ptr) {
            fprintf(stderr, "[overlay] getPhysicalDisplayToken 返回空\n");
            return false;
        }
        cached.store(found.ptr);
        token.ptr = found.ptr;
    }

    auto* buffer = static_cast<uint32_t*>(blob(0x400));
    // ui::DisplayState { LayerStack; Rotation; Size layerStackSpaceRect; }：尺寸跟着旋转，也反映 wm size 的设置
    // Android 10 的 DisplayInfo：开头的 w、h 是物理尺寸，既不跟着旋转，也不反映 wm size。
    // 要用的是偏移 48 处的 viewportW、viewportH，它们的含义和 layerStackSpaceRect 相同。旋转是偏移 24 处的一个字节
    void* query = s->display_state ? s->display_state : s->display_info;
    const size_t index = s->display_state ? 2 : 12;
    int32_t err = reinterpret_cast<QueryDisplay>(query)(&token, buffer);
    if (err != 0) {
        fprintf(stderr, "[overlay] 查询屏幕信息返回 %d\n", err);
        free(buffer);
        return false;
    }
    out[0] = buffer[index];
    out[1] = buffer[index + 1];
    out[2] = s->display_state ? buffer[1] : (buffer[6] & 0xFF);
    free(buffer);
    return true;
}

// 创建图层，返回可以交给 vkCreateAndroidSurfaceKHR 的 ANativeWindow*；失败返回 nullptr，原因打印到 stderr。
//
// w、h 是图层的尺寸，单位是“逻辑显示坐标”的像素：这个坐标系跟着屏幕旋转，原点总在当前方向的左上角。
extern "C" ANativeWindow* overlay_create(uint32_t w, uint32_t h, const OverlaySymbols* s) {
    // ---- 1. 连接 SurfaceFlinger ----
    // 构造函数只初始化成员；真正的连接在 onFirstRef() 里建立，
    // 而 onFirstRef() 由 RefBase 在“第一次 incStrong”时调用，所以这里手动 incStrong 一次
    void* client = blob(0x1000);
    reinterpret_cast<Ctor>(s->client_ctor)(client);
    reinterpret_cast<IncStrong>(s->inc_strong)(client, client);

    // ---- 2. 创建图层 ----
    // flags = 0：不加 eOpaque，SurfaceFlinger 才会按像素的 alpha 混合（Vulkan 侧对应 compositeAlpha = INHERIT）
    // parent 为空：作为根图层。只有拥有 SurfaceFlinger 特权的进程才能这样做（root，或者有
    // ACCESS_SURFACE_FLINGER 权限的 shell 用户）
    void* name = blob(0x40);
    reinterpret_cast<String8Ctor>(s->string8_ctor)(name, "mc-esp-overlay");
    void* metadata = blob(0x400);
    reinterpret_cast<Ctor>(s->metadata_ctor)(metadata);
    Sp no_parent;
    const void* parent = s->parent_is_sp ? &no_parent : nullptr;
    Sp sc = reinterpret_cast<CreateSurface>(s->create_surface)(
        client, name, w, h, kPixelFormatRgba8888, 0, parent, metadata, nullptr);
    if (!sc.ptr) {
        fprintf(stderr, "[overlay] createSurface 返回空\n");
        return nullptr;
    }

    // ---- 3. 用一个事务设置图层属性 ----
    void* tx = reinterpret_cast<TransactionCreate>(s->transaction_create)();
    if (!tx) {
        fprintf(stderr, "[overlay] ASurfaceTransaction_create 返回空\n");
        return nullptr;
    }
    reinterpret_cast<SetLayer>(s->set_layer)(tx, &sc, 0x7FFFFFFF);  // z 序最大：盖在所有窗口上面
    reinterpret_cast<Show>(s->show)(tx, &sc);
    // 标记为可信覆盖层。Android 12+ 会丢弃“穿过不可信且不透明度 > 0.8 的覆盖层”的触摸（防点击劫持）。
    // 我们的图层属于 uid 0，对游戏来说是别人的覆盖层，不标记的话游戏收不到任何触摸。SDK 29 没有这个接口，也没有这个限制
    if (s->set_trusted) reinterpret_cast<SetTrusted>(s->set_trusted)(tx, &sc, true);
    reinterpret_cast<TransactionApply>(s->transaction_apply)(tx);

    // ---- 4. 取出 Surface，在其中定位 ANativeWindow ----
    Sp surface = reinterpret_cast<GetSurface>(s->get_surface)(sc.ptr);
    if (!surface.ptr) {
        fprintf(stderr, "[overlay] getSurface 返回空\n");
        return nullptr;
    }
    // ANativeWindow 是 Surface 的一个基类，但它在对象里的偏移随版本变化（SDK 37 上是 +0x10，
    // 前面多了别的基类），所以按结构体开头的魔数找，而不是假设偏移为 0
    auto* bytes = static_cast<uint8_t*>(surface.ptr);
    for (size_t off = 0; off < 0x100; off += 8) {
        if (*reinterpret_cast<uint32_t*>(bytes + off) == kWindowMagic) {
            return reinterpret_cast<ANativeWindow*>(bytes + off);
        }
    }
    fprintf(stderr, "[overlay] 在 Surface 里没找到 ANativeWindow 魔数\n");
    return nullptr;
}
