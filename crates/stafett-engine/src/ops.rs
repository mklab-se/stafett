//! wip
use crate::Engine;
use serde_json::Value;
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("{0}")]
    Bad(String),
}
pub struct OpDef {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
    pub read_only: bool,
}
pub fn all() -> &'static [OpDef] {
    &[]
}
pub async fn run(_e: &Engine, _op: &str, _a: Value) -> Result<String, OpError> {
    Err(OpError::Bad("wip".into()))
}
