use crate::{
    comm::{
        enums::{
            custom_message::CustomMsg,
            error::ConanError,
            internal::Internal,
            ipccmd::IPCCmd,
            ipcres::IPCRes,
            msg::{Msg, SlaveCmd},
        },
        from_bytes,
        notification::ConanNotif,
        to_bytes,
    },
    config::parse_config,
    constants::{ADDRESS_LENGTH, MLS_ADMIN_ID},
    entities::slave::Slave,
    extras::mls_provider::ConanMlsProvider,
    mls::{ConanGroup, ConanGroupError},
};
use conan_extras::{codec::JsonCodec, generate_name, logs::Log};
use conan_kademlia::{RoutingTable, nodeid::NodeId};
use conandatabase::{
    ConnectionClone, FromConnection,
    entities::{
        chat::{Chat, ChatData},
        group::{ConnectionGroup, DBGroup},
        group_chat::{ConnectionGroupChat, GroupChat},
        member::GroupMember,
        peer::{Peer, PeerData},
    },
    error::DatabaseError,
    rusqlite::Connection,
};
use openmls::{
    extensions::UnknownExtension,
    framing::ApplicationMessage,
    group::{GroupId, MlsGroup, QueuedProposal, StagedCommit},
    messages::proposals::Proposal,
    prelude::{
        DeserializeBytes, KeyPackage, MlsMessageBodyOut, MlsMessageIn, ProcessedMessageContent,
        Welcome, tls_codec::Serialize,
    },
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_sqlite_storage::{Codec, SqliteStorageProvider};
use safelog::DisplayRedacted;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{Arc, RwLock},
};
use tokio::sync::broadcast;
use tor_hsservice::HsId;
use tor_llcrypto::pk::ed25519::ExpandedKeypair;
pub struct CommandHandler<C = JsonCodec>
where
    C: Codec,
{
    peers: Arc<RwLock<HashMap<u16, Slave>>>,
    groups: Arc<RwLock<HashMap<u16, (MlsGroup, RoutingTable)>>>,
    dbconn: Connection,
    msg_sen: broadcast::Sender<IPCRes>,
    openmls_store: SqliteStorageProvider<C, Connection>,
    /// here `u8` refers to peers associated with the given group id before joining
    invitation_memory: Arc<RwLock<HashMap<u16, Vec<u8>>>>,
    identity_key: ExpandedKeypair,
    provider: ConanMlsProvider,
    signer: SignatureKeyPair,
    asst_sndr: std::sync::mpsc::Sender<Internal>,
}
impl CommandHandler {
    pub fn new(
        peers: Arc<RwLock<HashMap<u16, Slave>>>,
        groups: Arc<RwLock<HashMap<u16, (MlsGroup, RoutingTable)>>>,
        invitation_memory: Arc<RwLock<HashMap<u16, Vec<u8>>>>,
        msg_sen: broadcast::Sender<IPCRes>,
        expanded_key: ExpandedKeypair,
        provider: ConanMlsProvider,
        sndr: std::sync::mpsc::Sender<Internal>,
    ) -> Self {
        let config = parse_config().unwrap();
        let dbconn = Connection::open(&config.db_path).unwrap();
        let openmls_store = SqliteStorageProvider::from_db(&dbconn.openmls()).unwrap();
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&expanded_key);
        Self {
            peers,
            groups,
            dbconn,
            msg_sen,
            openmls_store,
            invitation_memory,
            identity_key: expanded_key,
            provider,
            signer,
            asst_sndr: sndr,
        }
    }

    pub fn handle_msg_text(&self, idx: u16, text: String) -> Result<(), Box<dyn Error>> {
        let chat = Chat::chat_to_rec(&text, idx);
        for _ in 0..3 {
            if let Err(e) = self.dbconn.insert_chat(chat.clone()) {
                Log::err(&format!("Error inserting chat: {e}"));
            } else {
                break;
            }
        }
        self.msg_sen.send(IPCRes::Text(idx, text.clone()))?;
        let Ok(Some(target)) = self.dbconn.get_peer_from_id(idx) else {
            _ = self
                .msg_sen
                .send(IPCRes::Error("Cannot find peer in conandatabase.".into()));
            return Err("Did not find connection.".into());
        };
        ConanNotif::Text(target.name, text).notify()?;
        Ok(())
    }

    pub fn handle_msg_verified(&self) -> Result<(), Box<dyn Error>> {
        self.msg_sen
            .send(IPCRes::Notification("Verified.".into()))?;
        ConanNotif::Sys("Peer Verified".into()).notify()?;
        Ok(())
    }

    /// Handle [`Msg::JoinGroup`] cmd from peer
    /// Replies with `KeyPackage` to sender
    /// Step 2 of Joining Group
    /// # Errors
    /// * [`ConanError::NotFound`]
    /// * [`ConanError::ParseError`]
    pub fn handle_msg_join(&self, peer_idx: u16) -> Result<(), Box<dyn Error>> {
        Log::debug("Accepting Invitation to Join Group..");
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&self.identity_key);
        let peers = Arc::clone(&self.peers);
        let provider = ConanMlsProvider::new(&self.dbconn.openmls())?;
        let addr = self.dbconn.get_peer_from_id(1)?.unwrap().address;
        let key_package = MlsGroup::key_package_bundle(&signer, &provider, &addr)?;
        let Ok(mut peers) = peers.write() else {
            return Err(ConanError::ParseError.into());
        };
        let Some(peer) = peers.get_mut(&peer_idx) else {
            return Err(ConanError::NotFound("Peer".to_string()).into());
        };
        let key_package_ser = to_bytes(key_package.key_package())?;
        peer.command_sender
            .send(SlaveCmd::Msg(Msg::KeyPackage(key_package_ser)))?;
        Log::debug(&format!("KeyPackage sent to peer_id: {peer_idx}"));
        Ok(())
    }

    /// Handle [`Msg::KeyPackage`] cmd from peer
    /// Step 3 of Joining Group
    /// # Errors
    /// * [`ConanError::NotFound`]
    /// * [`ConanGroupError::NotFound`]
    pub fn handle_msg_keypackage(&self, peer_idx: u16, data: &[u8]) -> Result<(), Box<dyn Error>> {
        Log::debug("Parsing Peer's KeyPackage..");
        let key_package = from_bytes::<KeyPackage>(data)?;
        let invitation = self.invitation_memory.write().unwrap();

        let Some(group_id) = invitation.get(&peer_idx) else {
            return Err(ConanError::NotFound("Invitation".to_string()).into());
        };
        let mut groups = self.groups.write().unwrap();
        let (_grp_idx, (target_group, rt_table)) = if let Some(target_group) = groups
            .iter_mut()
            .find(|f| f.1.0.group_id().as_slice() == group_id)
        {
            target_group
        } else {
            Log::warn("Group not in memory, extracting from Database.");
            self.asst_sndr
                .send(Internal::IPCCmd(IPCCmd::InitiateGroup(group_id.clone())))?;
            let grp = MlsGroup::load(&self.openmls_store, &GroupId::from_slice(group_id))?
                .ok_or(ConanGroupError::NotFound)?;
            let dbgrp = self.dbconn.get_group_by_group_id(group_id)?;
            let me = self.dbconn.get_peer_from_id(1)?.unwrap();
            let mut table = RoutingTable::new(&me.address);
            self.fill_routing_table(&mut table, dbgrp.id)?;
            groups.insert(dbgrp.id, (grp, table));
            let Some(target_group) = groups
                .iter_mut()
                .find(|f| f.1.0.group_id().as_slice() == group_id)
            else {
                return Err(ConanGroupError::NotFound.into());
            };
            target_group
        };
        // Adding the joinee via it's `KeyPackage`
        let (commit, welcome) =
            target_group.add_member(&self.provider, &self.signer, &key_package)?;
        // adding joinee to routing table
        let dbpeer = self
            .dbconn
            .get_peer_from_id(peer_idx)?
            .ok_or(DatabaseError::NotFound)?;
        rt_table.add_peer(&dbpeer.address);
        let mut peers = self.peers.write().unwrap();
        let Some(peer) = peers.get_mut(&peer_idx) else {
            return Err(ConanError::NotFound("Peer".into()).into());
        };
        let MlsMessageBodyOut::Welcome(welcome) = welcome.body().clone() else {
            return Err("No Welcome found. Ignoring.".into());
        };
        peer.command_sender
            .send(SlaveCmd::Msg(Msg::Welcome(welcome)))?;

        target_group.merge_pending_commit(&self.provider)?;

        let members = target_group.get_members()?;

        for m in &members {
            let dbpeer = self
                .dbconn
                .get_peer_from_addr(m)?
                .ok_or(ConanGroupError::NotFound)?;
            if dbpeer.id == 1 {
                continue;
            }
            if let Some(peer) = peers.get(&dbpeer.id) {
                peer.command_sender.send(SlaveCmd::Msg(Msg::GroupAction(
                    target_group.group_id().to_vec(),
                    commit.tls_serialize_detached()?,
                )))?;
            }
        }
        Ok(())
    }

    pub fn handle_msg_welcome(
        &self,
        peer_idx: u16,
        welcome: Welcome,
    ) -> Result<(), Box<dyn Error>> {
        // parsed by the receiver
        Log::debug("Parsing Group Welcome..");
        let mut peers = self.peers.write().unwrap();
        let Some(peer) = peers.get_mut(&peer_idx) else {
            return Err(ConanError::NotFound("Peer".to_string()).into());
        };
        let mls_grp = MlsGroup::join_group(&self.provider, welcome)?;
        let grp_id = mls_grp.group_id().to_vec();

        let dbgroup = DBGroup::new(grp_id.clone(), generate_name(3..8));
        let dbgroup = self.dbconn.insert_group(dbgroup)?;
        for m in mls_grp.get_members()? {
            let is_admin = self.dbconn.get_peer_from_addr(&m)?.is_some() && mls_grp.is_admin(&m)?;
            let peer = Peer::build(&generate_name(3..10), m, false);
            self.dbconn.insert_member(dbgroup.id, peer, is_admin)?;
        }
        peer.command_sender
            .send(SlaveCmd::Msg(Msg::GroupVerified(grp_id)))?;

        self.asst_sndr
            .send(Internal::IPCCmd(IPCCmd::GroupConnect(dbgroup.id)))?;
        Ok(())
    }

    pub fn handle_msg_group_verified(
        &self,
        peer_idx: u16,
        group_id: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        // parsed by the sender
        Log::debug("Group Verified. Proceeding..");
        // removing from invitation memory, because the exchange is complete
        self.invitation_memory.write().unwrap().remove(&peer_idx);
        let mlsgrp = MlsGroup::load(&self.openmls_store, &GroupId::from_slice(group_id))?
            .ok_or(ConanError::NotFound("Group".to_string()))?;
        let peer = self
            .dbconn
            .get_peer_from_id(peer_idx)?
            .ok_or(ConanError::NotFound("Peer".to_string()))?;
        let db_group = self.dbconn.get_group_by_group_id(group_id)?;
        let me = self.dbconn.get_peer_from_id(1)?.unwrap();
        let mut table = RoutingTable::new(&me.address);
        self.fill_routing_table(&mut table, db_group.id)?;
        table.add_peer(&peer.address);
        if let Ok(mut groups) = self.groups.write() {
            groups.insert(db_group.id, (mlsgrp, table));
        }
        // the group is already saved in initializers database
        // so it can be retrieved
        let db_group = self.dbconn.get_group_by_group_id(group_id)?;

        // Inserting member in database
        self.dbconn.insert_member(db_group.id, peer, false)?;
        ConanNotif::Sys("Group Exchange Complete.".into()).notify()?;
        Ok(())
    }

    pub fn handle_msg_group_error(&self, peer_idx: u16, err: String) -> Result<(), Box<dyn Error>> {
        let Ok(mut invitation) = self.invitation_memory.write() else {
            return Err(ConanError::ParseError.into());
        };
        let group_id = invitation
            .remove(&peer_idx)
            .ok_or(ConanError::NotFound("Invitation".to_string()))?;
        let group_id = GroupId::from_slice(&group_id);
        let mut groups = self.groups.write().unwrap();
        let Some((_grp_idx, (group, rt_table))) =
            groups.iter_mut().find(|f| f.1.0.group_id() == &group_id)
        else {
            return Err(ConanError::NotFound("Group".to_string()).into());
        };
        let peer = self
            .dbconn
            .get_peer_from_id(peer_idx)?
            .ok_or(DatabaseError::NotFound)?;
        rt_table.remove_peer(&NodeId::from(peer.address));
        group.clear_pending_commit(&self.openmls_store)?;
        let db_group = self.dbconn.get_group_by_group_id(&group_id.to_vec())?;
        if group.members().next().is_none() {
            groups.remove(&db_group.id);
        }
        ConanNotif::Sys(err).notify()?;
        Ok(())
    }

    pub fn handle_group_actions(
        &self,
        peer_idx: u16,
        group_id: &[u8],
        raw_msg: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        let (mls_msg, _) = MlsMessageIn::tls_deserialize_bytes(raw_msg)?;
        let dbgroup = self.dbconn.get_group_by_group_id(group_id)?;
        let message = mls_msg.clone().try_into_protocol_message()?;
        let processed_message = if let Ok(mut groups) = self.groups.write()
            && let Some((group, _rt_table)) = groups.get_mut(&dbgroup.id)
        {
            group.process_message(&self.provider, message)?
        } else {
            self.asst_sndr
                .send(Internal::Msg(Msg::InitiateGroup(dbgroup.group_id)))?;
            Log::debug("Initiate Group");
            return Err(ConanError::NotFound("Group".to_string()).into());
        };
        let sender_addr: [u8; 32] = processed_message
            .credential()
            .serialized_content()
            .try_into()
            .unwrap();
        let content = processed_message.into_content();
        match content {
            // Application message will always send `CustomMsg`
            ProcessedMessageContent::ApplicationMessage(msg) => {
                Log::debug("Application Message");
                self.process_application_message(peer_idx, group_id, msg, &sender_addr)?;
            }
            ProcessedMessageContent::ProposalMessage(proposal) => {
                Log::debug("Proposal Message");
                self.handle_proposal_message(group_id, &proposal, &sender_addr)?;
            }
            ProcessedMessageContent::StagedCommitMessage(commit) => {
                Log::debug("Staged Commit Message");
                self.handle_staged_commit_messsage(group_id, &sender_addr, *commit)?;
            }
            _ => {}
        }
        // forwarding whatever message we get to other members
        if let Ok(mut groups) = self.groups.write()
            && let Some((group, _)) = groups.get_mut(&dbgroup.id)
        {
            self.forward_message(raw_msg, dbgroup.id, group)?;
        }
        Ok(())
    }

    fn process_application_message(
        &self,
        peer_idx: u16,
        group_id: &[u8],
        msg: ApplicationMessage,
        sender_addr: &[u8; 32],
    ) -> Result<(), Box<dyn Error>> {
        Log::debug("Application Message");
        let content = msg.into_bytes();
        let data: CustomMsg = from_bytes(&content)?;
        match data {
            CustomMsg::Text(data) => {
                let dbgroup = self.dbconn.get_group_by_group_id(group_id)?;
                ConanNotif::Text(dbgroup.name.clone(), data.clone()).notify()?;
                let gc = GroupChat {
                    id: 0,
                    group_id: dbgroup.id,
                    sender_id: peer_idx,
                    data,
                    time: String::new(),
                };
                self.dbconn.insert_group_chat(gc)?;
            }
            CustomMsg::RemoveFromGroup(group_id, peer_addr) => {
                self.handle_removed_from_group(sender_addr, &peer_addr, &group_id)?;
            }
        }
        Ok(())
    }

    fn handle_proposal_message(
        &self,
        group_id: &[u8],
        proposal: &QueuedProposal,
        sender_addr: &[u8; 32],
    ) -> Result<(), Box<dyn Error>> {
        let mut groups = self.groups.write().unwrap();
        let dbgroup = self.dbconn.get_group_by_group_id(group_id)?;
        let Some((group, _rt_table)) = groups.get_mut(&dbgroup.id) else {
            self.asst_sndr
                .send(Internal::Msg(Msg::InitiateGroup(dbgroup.group_id)))?;
            return Err(ConanError::NotFound("Group".to_string()).into());
        };
        Log::debug(&format!(
            "Proposal Message: {:?}",
            proposal.proposal().proposal_type()
        ));

        // for now we only act on members asking to leave on their own
        if !matches!(proposal.proposal(), Proposal::SelfRemove) {
            return Ok(());
        }
        if group.am_i_admin().is_err() {
            return Ok(());
        }
        // The proposal sender is the member that wants to leave. Resolve it
        // to a peer and remove it from the group, producing a removal commit.
        let sender_peer = self
            .dbconn
            .get_peer_from_addr(sender_addr)?
            .ok_or(ConanGroupError::NotFound)?;
        let commit = group.remove_member(&sender_peer, &self.provider, &self.signer)?;

        let members = group.get_members()?;
        let peers = self.peers.read().unwrap();
        for m in &members {
            let dbpeer = self
                .dbconn
                .get_peer_from_addr(m)?
                .ok_or(ConanGroupError::NotFound)?;
            // skip self; the leaving member is already gone from `members`
            if dbpeer.id == 1 {
                continue;
            }
            if let Some(peer) = peers.get(&dbpeer.id) {
                peer.command_sender.send(SlaveCmd::Msg(Msg::GroupAction(
                    group.group_id().to_vec(),
                    commit.tls_serialize_detached()?,
                )))?;
            }
        }
        // keep the local database in sync with the MLS group state
        self.dbconn.remove_member(sender_peer.id, dbgroup.id)?;
        Ok(())
    }

    fn handle_staged_commit_messsage(
        &self,
        group_id: &[u8],
        sender_addr: &[u8; 32],
        commit: StagedCommit,
    ) -> Result<(), Box<dyn Error>> {
        let mut groups = self.groups.try_write().unwrap();
        let dbgroup = self.dbconn.get_group_by_group_id(group_id)?;
        let Some((group, _rt_table)) = groups.get_mut(&dbgroup.id) else {
            self.asst_sndr
                .send(Internal::Msg(Msg::InitiateGroup(dbgroup.group_id)))?;
            return Err(ConanError::NotFound("Group".to_string()).into());
        };
        if !group.is_admin(sender_addr)? {
            let db_peer = self
                .dbconn
                .get_peer_from_addr(sender_addr)?
                .ok_or(ConanGroupError::NotFound)?;
            self.msg_sen.send(IPCRes::Error(format!(
                "Caution: {} tried to pass admin actions",
                db_peer.name
            )))?;
            return Err(ConanGroupError::NotAdmin.into());
        }
        if let Some(UnknownExtension(recv_data)) =
            commit.group_context().extensions().unknown(MLS_ADMIN_ID)
            && let Some(UnknownExtension(stored_data)) = group.extensions().unknown(MLS_ADMIN_ID)
            && recv_data != stored_data
        {
            let admins = group.admins()?;
            self.update_admins(dbgroup.id, &admins, recv_data)?;
        }
        for p in commit.add_proposals() {
            let kp = p.add_proposal().key_package();
            let cred = kp
                .leaf_node()
                .credential()
                .serialized_content()
                .try_into()
                .unwrap();
            let peer = if let Some(peer) = self.dbconn.get_peer_from_addr(cred)? {
                peer
            } else {
                Peer::build(&generate_name(3..8), *cred, false)
            };
            self.dbconn.insert_member(dbgroup.id, peer, false)?;
        }
        for p in commit.remove_proposals() {
            let kp = p.remove_proposal();
            let member = group
                .member_at(kp.removed())
                .ok_or(ConanError::NotFound("Member".to_string()))?;
            let addr = member.credential.serialized_content().try_into().unwrap();
            let peer = self.dbconn.get_peer_from_addr(addr)?.unwrap();
            self.dbconn.remove_member(peer.id, dbgroup.id)?;
        }
        group.merge_staged_commit(&self.provider, commit)?;
        Ok(())
    }

    fn update_admins(
        &self,
        group_id: u16,
        old: &[[u8; 32]],
        list: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        let old_set = HashSet::<&[u8; 32]>::from_iter(old.iter());
        let mut new_set = HashSet::new();
        let mut promote_list = vec![];
        let mut demote_list = vec![];
        // scanning the list for promoted members
        list.as_chunks::<ADDRESS_LENGTH>().0.iter().for_each(|c| {
            new_set.insert(c);
            if !old_set.contains(c) {
                promote_list.push(c);
            }
        });
        // scanning the list for demoted members
        for c in old {
            if !new_set.contains(c) {
                demote_list.push(c);
            }
        }
        for addr in promote_list {
            let peer = self.dbconn.get_peer_from_addr(addr)?.unwrap();
            self.dbconn.promote_member(peer.id, group_id)?;
        }
        for addr in demote_list {
            let peer = self.dbconn.get_peer_from_addr(addr)?.unwrap();
            self.dbconn.demote_member(peer.id, group_id)?;
        }
        Ok(())
    }

    pub fn handle_initiate_group(&self, group_id: Vec<u8>) -> Result<(), Box<dyn Error>> {
        self.asst_sndr
            .send(Internal::IPCCmd(IPCCmd::InitiateGroup(group_id)))?;
        Ok(())
    }

    pub fn remove_peer(&self, peer_idx: u16) -> Result<(), Box<dyn Error>> {
        if let Ok(mut guard) = self.peers.write()
            && let Some(conn) = guard.remove(&peer_idx)
        {
            Log::info(&format!("Removing Connection: {}", conn.id));
            if let Ok(Some(peer)) = self.dbconn.get_peer_from_id(conn.id) {
                _ = ConanNotif::Sys(format!("{} disconnected.", peer.name));
            }
        }
        let peers = self.peers.write().unwrap();
        let mut groups_to_kick = vec![];
        if let Ok(mut groups) = self.groups.write() {
            let mut group_vec = groups.iter_mut().collect::<Vec<_>>();
            for (idx, (grp, rt_table)) in &mut group_vec {
                let dbpeer = self.dbconn.get_peer_from_id(peer_idx)?.unwrap();
                rt_table.remove_peer(&NodeId::from(dbpeer.address));
                let mut members = grp.get_members()?;
                for idx in 0..members.len() {
                    let Some(m) = &members.get(idx) else {
                        continue;
                    };
                    let peer = self.dbconn.get_peer_from_addr(m)?.unwrap();
                    if peers.contains_key(&peer.id) {
                        members.remove(idx);
                    }
                }
                if !members.is_empty() {
                    groups_to_kick.push(**idx);
                }
            }
        }
        let mut groups = self.groups.write().unwrap();
        for idx in groups_to_kick {
            groups.remove(&idx);
        }
        Ok(())
    }

    fn forward_message(
        &self,
        raw_msg: &[u8],
        id: u16,
        group: &mut MlsGroup,
    ) -> Result<(), Box<dyn Error>> {
        Log::debug("Forwarding messages to other members");
        let mut members_to_send = vec![];
        {
            let dbmembers = self.dbconn.list_members(id)?;
            let active_peers = self.peers.write().unwrap();
            for (peer, _) in dbmembers {
                if active_peers.contains_key(&peer.id) {
                    let peer = self.dbconn.get_peer_from_id(peer.id)?.unwrap();
                    members_to_send.push(peer);
                }
            }
        }
        // Forwarding incoming messages to
        self.asst_sndr.send(Internal::Msg(Msg::GroupAction(
            group.group_id().to_vec(),
            raw_msg.to_vec(),
        )))?;
        Ok(())
    }

    pub fn fill_routing_table(
        &self,
        table: &mut RoutingTable,
        grp_id: u16,
    ) -> Result<(), Box<dyn Error>> {
        let members = self.dbconn.list_members(grp_id)?;
        for member in members {
            table.add_peer(&member.0.address);
        }
        Ok(())
    }

    /// Triggered when self is kicked out from a group
    /// `peer_addr` - who to kick
    /// `group_id` - from where to kick
    pub fn handle_removed_from_group(
        &self,
        sender_addr: &[u8; 32],
        peer_addr: &[u8; 32],
        group_id: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        let sender = self.dbconn.get_peer_from_addr(sender_addr)?.unwrap();
        let target_addr = HsId::from(*peer_addr).display_unredacted().to_string();
        Log::debug(&format!("Member to remove: {target_addr}"));
        let dbgrp = self.dbconn.get_group_by_group_id(group_id)?;
        let target_peer = self.dbconn.get_peer_from_addr(peer_addr)?.unwrap();
        let self_peer = self.dbconn.get_peer_from_id(1).unwrap().unwrap();
        let guard = Arc::clone(&self.groups);
        let mut groups = guard.write().unwrap();
        let (group, _) = groups.get_mut(&dbgrp.id).ok_or(ConanGroupError::NotFound)?;

        // if sender is not an admin, do nothing
        if !group.is_admin(&sender.address)? {
            Log::debug("checkpoint 4");
            let who = if sender_addr == peer_addr {
                "you"
            } else {
                "someone"
            };
            self.msg_sen.send(IPCRes::Notification(format!(
                "{} tried to remove {}.",
                sender.name, who
            )))?;
            // FEATURE: make an alarming signal
            // self.asst_sndr.send(Internal::Msg(Msg::Suspicious()));
            return Ok(());
        }
        // check if target matches self address, then delete group
        // NOTE: no use changing this, because removed member won't be receiving any messages anymore
        if self_peer.address == target_peer.address {
            group.delete(&self.openmls_store)?;
            self.msg_sen.send(IPCRes::Notification(format!(
                "You were kicked out from {}",
                dbgrp.name
            )))?;
            Log::debug("checkpoint 2");
            self.dbconn.delete_group(dbgrp.id)?;
        } else {
            Log::err("Self peer & target peer mismatch");
        }
        Ok(())
    }
}
