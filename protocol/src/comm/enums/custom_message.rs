use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum CustomMsg {
    /// Text for Group
    Text(String),
    /// Signal to remove from group (group ID, peer addr in `HsId`)
    RemoveFromGroup(Vec<u8>, [u8; 32]),
}
