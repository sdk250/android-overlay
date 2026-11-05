use std::sync::Arc;

use thiserror::Error;


pub type Result<T, E = Error> = std::result::Result<T, E>;


/// 渲染层的错误：哪个模块、出了什么问题
#[derive(Debug, Clone, Error)]
#[error("{0}: {1}")]
pub struct Error(pub(crate) &'static str, pub(crate) Arc<str>);
