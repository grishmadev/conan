use bincode::{Decode, Encode};
use conandatabase::entities::peer::Peer;
use safelog::DisplayRedacted;
use serde::{Deserialize, Serialize};
use tor_hsservice::HsId;

#[derive(Debug, Clone, PartialEq, Eq, Decode, Encode, Deserialize, Serialize)]
pub struct DisplayPeer {
    pub id: u16,
    pub name: String,
    pub address: String,
    pub connected: bool,
    pub is_friend: bool,
}

pub trait PeerAddrToStr {
    fn to_display_peer(self) -> DisplayPeer;
    fn addr_str(&self) -> String;
}

impl PeerAddrToStr for Peer {
    fn to_display_peer(self) -> DisplayPeer {
        let addr = self.addr_str();
        DisplayPeer {
            id: self.id,
            name: self.name,
            address: addr,
            connected: self.connected,
            is_friend: self.is_friend,
        }
    }
    fn addr_str(&self) -> String {
        HsId::from(self.address).display_unredacted().to_string()
    }
}
