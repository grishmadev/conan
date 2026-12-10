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
        to_bytes,
    },
    config::ConanConfig,
    constants::{BOUNDED_CHANNEL_SIZE, CONSISTENT_CONNECTION_LIMIT},
    entities::{manager_assistant::CommandHandler, slave::Slave},
    extras::mls_provider::ConanMlsProvider,
    mls::{ConanGroup, ConanGroupError},
    operations::{connect_as_dialer, signing_key, single_connect_as_dialer},
};
use arti_client::{BootstrapBehavior, TorClient, TorClientConfig, config::CfgPath};
use conan_extras::{codec::JsonCodec, logs::Log};
use conan_kademlia::{RoutingTable, nodeid::NodeId};
use conandatabase::{
    ConnectionClone,
    entities::{
        group::ConnectionGroup,
        group_chat::{ConnectionGroupChat, GroupChat},
        member::GroupMember,
        peer::{Peer, PeerData},
    },
    error::DatabaseError,
    rusqlite::Connection,
};
use futures::{StreamExt, stream::BoxStream};
use openmls::{
    group::{GroupId, MlsGroup},
    prelude::{MlsMessageOut, tls_codec::Serialize},
};
use openmls_sqlite_storage::SqliteStorageProvider;
use safelog::DisplayRedacted;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;
use tor_cell::relaycell::msg::Connected;
use tor_hsservice::{HsId, HsNickname, OnionServiceConfig, RendRequest, RunningOnionService};
use tor_llcrypto::pk::ed25519::ExpandedKeypair;

pub struct Manager {
    pub tor_client: Arc<TorClient<tor_rtcompat::PreferredRuntime>>,
    /// NOTE: Only for assigning to `Slaves`, not to be used by manager itself
    pub response_sender: broadcast::Sender<(u16, Internal)>,
    pub stream: Option<BoxStream<'static, RendRequest>>,
    pub service: Arc<RunningOnionService>,
    /// Database Connection
    pub dbconn: Connection,
    /// States whether Server Ready or not
    pub server_ready: AtomicBool,
    /// Channel for sending message to Master
    pub msg_sender: broadcast::Sender<IPCRes>,
    /// Used for receiving messages from Slaves and transferring them to Master
    pub response_receiver: broadcast::Receiver<(u16, Internal)>,
    /// Waitlist for remembering peers who are **connecting** or in queue of connecting right now
    pub waitlist: HashSet<u16>,
    /// `HashMap` for tracking active peers
    pub peers: Arc<RwLock<HashMap<u16, Slave>>>,
    /// `HashMap` for tracking active Groups
    pub groups: Arc<RwLock<HashMap<u16, (MlsGroup, RoutingTable)>>>,
    /// `HashMap` for tracking temporary Groups
    /// here `u16` refers to peers (not group) associated with the given group
    pub invitation_memory: Arc<RwLock<HashMap<u16, Vec<u8>>>>,
    /// Paths chosen during startup
    pub config: ConanConfig,
    /// Identity Key
    pub identity_key: ExpandedKeypair,
    /// `OpenMls` Provider
    pub provider: ConanMlsProvider,
    /// Sender part of the channel to communicate with manager assistant
    pub asst_sndr: std::sync::mpsc::Sender<Internal>,
    /// Receiver part of the channel to communicate with manager assistant
    pub asst_recv: Option<std::sync::mpsc::Receiver<Internal>>,
    /// Sender part of the channel to communicate with main loop
    pub worker_sender: std::sync::mpsc::Sender<IPCCmd>,
}

impl Manager {
    /// # Errors
    pub async fn create(
        msg_sender: broadcast::Sender<IPCRes>,
        config: ConanConfig,
        worker_sender: std::sync::mpsc::Sender<IPCCmd>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut tor_config_builder = TorClientConfig::builder();
        let stream_timeout_config = tor_config_builder.stream_timeouts();
        // setting timeout to 20 secs bcoz we'd rather not wait 60 secs when its destined to fail
        stream_timeout_config.connect_timeout(Duration::from_secs(20));
        let storage_builder = tor_config_builder.storage();
        let state_path = CfgPath::new(config.arti_key_store.clone());
        let cache_path = CfgPath::new(config.cache_path.clone());
        storage_builder.cache_dir(cache_path).state_dir(state_path);
        let tor_config = tor_config_builder.build()?;

        Log::debug("Starting Server...");
        let tor_client = TorClient::builder()
            .bootstrap_behavior(BootstrapBehavior::OnDemand)
            .config(tor_config)
            .create_bootstrapped()
            .await?;

        let nickname = HsNickname::new("conan-daemon".to_string())?;
        let svc_config = OnionServiceConfig::builder().nickname(nickname).build()?;
        let service;
        let request_stream;
        match tor_client.launch_onion_service(svc_config) {
            Ok(Some((tservice, trequest_stream))) => {
                service = tservice;
                request_stream = trequest_stream;
            }
            Err(e) => return Err(format!("Error while launching tor server.\n{e}").into()),
            _ => {
                return Err("Could not launch onion service...".into());
            }
        }

        let hsid: tor_hsservice::HsId = match service.onion_address() {
            Some(s) => s,
            None => return Err("No HsId found.".into()),
        };
        Log::debug(&format!("Server Address: {}", hsid.display_unredacted()));
        let conn = Connection::open(&config.db_path)?;
        conn.execute(
            "INSERT INTO peer (id, name, address, is_friend) VALUES (1, 'Me', ?1, TRUE)
             ON CONFLICT(id) DO UPDATE SET address = excluded.address",
            [*hsid.as_ref()],
        )?;
        let (response_sender, response_receiver) =
            broadcast::channel::<(u16, Internal)>(BOUNDED_CHANNEL_SIZE);
        let (asst_sndr, asst_recv) = std::sync::mpsc::channel();
        let identity_key = signing_key().await?;
        let provider = ConanMlsProvider::new(&conn.openmls())?;

        Ok(Self {
            tor_client,
            stream: Some(request_stream.boxed()),
            service,
            server_ready: AtomicBool::new(false),
            dbconn: Connection::open(&config.db_path)?,
            waitlist: HashSet::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            groups: Arc::new(RwLock::new(HashMap::new())),
            invitation_memory: Arc::new(RwLock::new(HashMap::new())),
            msg_sender,
            response_receiver,
            response_sender,
            config,
            identity_key,
            provider,
            asst_sndr,
            asst_recv: Some(asst_recv),
            worker_sender,
        })
    }

    /// # Errors
    /// # Panics
    pub fn init_server(&mut self) -> Result<(), Box<dyn Error>> {
        Log::debug("Initializing Server.");
        let recv = self.asst_recv.take().unwrap();
        let ressen = self.worker_sender.clone();
        tokio::spawn(async move {
            while let Ok(msg) = recv.recv() {
                if let Internal::IPCCmd(cmd) = msg {
                    _ = ressen.send(cmd);
                }
            }
        });

        let mut stream = self.stream.take().unwrap();
        // spawn a thread for handling connections from network
        let msg_sender = self.msg_sender.clone();
        let response_sender = self.response_sender.clone();
        let peers = Arc::clone(&self.peers);
        let service = self.service.clone();
        tokio::spawn(async move {
            let msg_sender = msg_sender.clone();
            let response_sender = response_sender.clone();
            let peers = Arc::clone(&peers);
            let service = Arc::clone(&service);
            loop {
                while let Some(rendreq) = stream.next().await {
                    let msg_sender = msg_sender.clone();
                    let response_sender = response_sender.clone();
                    let peers = Arc::clone(&peers);
                    let service = Arc::clone(&service);
                    _ = msg_sender.send(IPCRes::Notification(
                        "Someone is trying to connect.".to_string(),
                    ));
                    Log::info("Peer Detected.");
                    tokio::spawn(async move {
                        match rendreq.accept().await {
                            Ok(mut stream) => {
                                while let Some(strreq) = stream.next().await {
                                    let service = Arc::clone(&service);
                                    let msg_sender = msg_sender.clone();
                                    let response_sender = response_sender.clone();
                                    match strreq.accept(Connected::new_empty()).await {
                                        Ok(stream) => {
                                            let (reader, writer) = tokio::io::split(stream);
                                            let mut conn = Slave::build(
                                                0,
                                                reader,
                                                writer,
                                                service,
                                                msg_sender,
                                                response_sender,
                                                None,
                                            )
                                            .unwrap();
                                            let peer_idx = match conn.connect_as_listener().await {
                                                Ok(s) => s,
                                                Err(e) => {
                                                    Log::err(&format!(
                                                        "Cannot connect as listener.\n{e}"
                                                    ));
                                                    continue;
                                                }
                                            };
                                            if conn.spawn_communication().is_ok() {
                                                Log::info(
                                                    "Slave Communication Pipeline Established.",
                                                );
                                            }
                                            if let Ok(mut peers) = peers.write() {
                                                peers.insert(peer_idx, conn);
                                            }
                                        }
                                        Err(e) => {
                                            Log::err(&format!("Error in connecting to peer: {e}"));
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                Log::err(&format!("Failed to complete handshake.\n{e}"));
                            }
                        }
                    });
                }
            }
        });

        tokio::spawn(async move {});

        Ok(())
    }

    /// Connects to Peer's Tor Address as a dialer (Seeking connection)
    /// # Errors
    /// # Panics
    pub fn connect_as_dialer(&mut self, addr: [u8; 32]) -> Result<(), Box<dyn Error>> {
        let tor_client = Arc::clone(&self.tor_client);
        let msg_sender = self.msg_sender.clone();
        let mut dbconn = Connection::open(&self.config.db_path)?;
        let response_sender = self.response_sender.clone();
        let peers = Arc::clone(&self.peers);
        if let Some(hsid) = self.service.onion_address()
            && HsId::from(addr) == hsid
        {
            msg_sender.send(IPCRes::Error("Cannot connect to Self.".to_string()))?;
            return Ok(());
        }
        // checking if peer is already in our connection
        {
            let peer = dbconn.get_peer_from_addr(&addr)?;
            if let Some(peer) = peer {
                #[allow(clippy::cast_possible_truncation)]
                if peers.read().unwrap().contains_key(&peer.id) {
                    msg_sender.send(IPCRes::Connected(peer.id, true))?;
                    msg_sender.send(IPCRes::Notification(format!(
                        "Already connected to {}",
                        peer.name
                    )))?;
                    return Ok(());
                }
            }
        }
        let service = Arc::clone(&self.service);
        let msg_sender = self.msg_sender.clone();
        tokio::spawn(async move {
            connect_as_dialer(
                tor_client,
                msg_sender,
                &mut dbconn,
                response_sender,
                peers,
                service,
                addr,
            )
            .await
            .unwrap();
        });
        Ok(())
    }

    /// # Errors
    pub fn get_mls_group_from_idx(&self, idx: u16) -> Result<MlsGroup, Box<dyn Error>> {
        let dbgrp = self.dbconn.get_group_by_idx(idx)?;
        let openmls_store = self.dbconn.openmls();
        let storage = SqliteStorageProvider::<JsonCodec, _>::new(&openmls_store);
        let mlsgrp = MlsGroup::load(&storage, &GroupId::from_slice(&dbgrp.group_id))?
            .ok_or(ConanGroupError::NotFound)?;
        Ok(mlsgrp)
    }

    /// # Errors
    pub fn make_peer_join_group(&self, peer_id: u16, group_idx: u16) -> Result<(), Box<dyn Error>> {
        Log::debug(&format!("joining peer: {peer_id}, group idx: {group_idx}"));
        #[allow(clippy::cast_possible_truncation)]
        let peers = Arc::clone(&self.peers);
        let Ok(mut peers) = peers.write() else {
            return Err(ConanError::ParseError.into());
        };
        #[allow(clippy::cast_possible_truncation)]
        let Some(target) = peers.get_mut(&peer_id) else {
            return Err(ConanError::NotFound("Peer".to_string()).into());
        };

        // Ask the Joinee to send its keypackage using [`Msg::JoinGroup`] cmd
        target.command_sender.send(SlaveCmd::Msg(Msg::JoinGroup))?;
        #[allow(clippy::cast_possible_truncation)]
        let Ok(mut groups) = self.groups.write() else {
            return Err(ConanError::ParseError.into());
        };
        let dbgroup = self.dbconn.get_group_by_idx(group_idx)?;
        Log::debug(&format!(
            "Loading group from database: {:?}",
            dbgroup.group_id
        ));
        let group = MlsGroup::load(
            self.provider.storage(),
            &GroupId::from_slice(&dbgroup.group_id),
        )?
        .ok_or(ConanGroupError::NotFound)?;
        // Loading it in memory
        Log::debug("Loading group in memory.");
        let me = self
            .dbconn
            .get_peer_from_id(1)?
            .ok_or(DatabaseError::NotFound)?;
        let mut table = RoutingTable::new(&me.address);
        self.fill_routing_table(&mut table, group_idx)?;
        groups.insert(group_idx, (group, table));
        if let Ok(mut invitation) = self.invitation_memory.write() {
            invitation.insert(peer_id, dbgroup.group_id);
        } else {
            return Err(ConanError::ParseError.into());
        }
        Ok(())
    }
    /// Used to setup Slave to Master communication Pipeline
    /// # Errors
    pub fn setup_slave_communication(&mut self) -> Result<(), Box<dyn Error>> {
        let mut rec = self.response_receiver.resubscribe();
        let msg_sen = self.msg_sender.clone();
        let peers = Arc::clone(&self.peers);
        let groups = Arc::clone(&self.groups);
        let invitation_memory = Arc::clone(&self.invitation_memory);
        let dbconn = self.dbconn.try_clone()?;
        let expanded_key =
            ExpandedKeypair::from_secret_key_bytes(self.identity_key.to_secret_key_bytes())
                .ok_or(ConanError::NotFound("Identity key".to_string()))?;
        let provider = ConanMlsProvider::new(&dbconn.openmls())?;
        self.server_ready.store(true, Ordering::SeqCst);
        let sndr = self.asst_sndr.clone();
        let msg_sender = self.msg_sender.clone();
        tokio::spawn(async move {
            let cmdhandler = CommandHandler::new(
                peers,
                groups,
                invitation_memory,
                msg_sen,
                expanded_key,
                provider,
                sndr,
            );
            while let Ok((peer_idx, internal)) = rec.recv().await {
                Log::debug(&format!("Running: {internal:?}"));
                let res = match internal {
                    Internal::Msg(msg) => match msg {
                        Msg::Text(text) => cmdhandler.handle_msg_text(peer_idx, text),
                        Msg::Verified => cmdhandler.handle_msg_verified(),
                        Msg::JoinGroup => cmdhandler.handle_msg_join(peer_idx),
                        Msg::KeyPackage(package) => {
                            cmdhandler.handle_msg_keypackage(peer_idx, &package)
                        }
                        Msg::Welcome(welcome) => cmdhandler.handle_msg_welcome(peer_idx, welcome),
                        Msg::GroupError(err) => cmdhandler.handle_msg_group_error(peer_idx, err),
                        Msg::GroupVerified(group_id) => {
                            cmdhandler.handle_msg_group_verified(peer_idx, &group_id)
                        }
                        Msg::GroupAction(group_id, message) => {
                            cmdhandler.handle_group_actions(peer_idx, &group_id, &message)
                        }
                        Msg::InitiateGroup(group_id) => cmdhandler.handle_initiate_group(group_id),
                        _ => unimplemented!(),
                    },
                    Internal::RemovePeer(idx) => cmdhandler.remove_peer(idx),
                    _ => unimplemented!(),
                };
                if let Err(err) = res {
                    eprintln!("ERR DUMP:\n{:#?}", err.source());
                    Log::err(&format!("Error in Msg: {err:#?}"));
                    _ = msg_sender.send(IPCRes::Error(format!("Error in Msg: {err}")));
                }
            }
        });
        Ok(())
    }

    /// # Errors
    /// # Panics
    pub fn connect_to_group(&mut self, group: MlsGroup) -> Result<(), Box<dyn Error>> {
        let dbgroup = self
            .dbconn
            .get_group_by_group_id(&group.group_id().to_vec())?;
        // getting only enough members to connect
        let members_to_connect = self.get_connecting_members(dbgroup.id)?;
        Log::debug("Connect Group");
        Log::debug(&format!("members to connect to: {members_to_connect:?}"));

        let mut set = tokio::task::JoinSet::new();

        for peer in members_to_connect.clone() {
            if peer.id == 1 {
                continue;
            }
            let tor_client = Arc::clone(&self.tor_client);
            let peers = Arc::clone(&self.peers);
            let service = Arc::clone(&self.service);
            let mut dbconn = Connection::try_clone(&self.dbconn)?;
            let msg_sender = self.msg_sender.clone();
            let response_sender = self.response_sender.clone();
            set.spawn(async move {
                single_connect_as_dialer(
                    tor_client,
                    service,
                    msg_sender,
                    &mut dbconn,
                    response_sender,
                    peers,
                    &peer.address,
                )
                .await
            });
        }
        // let mtc: HashSet<_> = members_to_connect.iter().map(|f| f.idcollect();
        let msg_sender = self.msg_sender.clone();
        let peers = Arc::clone(&self.peers);
        let group_id = dbgroup.group_id.clone();

        // let db_members = self.dbconn.list_members(dbgroup.id)?;
        tokio::spawn(async move {
            while let Some(Ok(res)) = set.join_next().await {
                let group_id = group_id.clone();
                if let Ok(idx) = res {
                    let peers = peers.write().unwrap();
                    if let Some(target) = peers.get(&idx) {
                        Log::debug("Sending initiate group command");
                        target
                            .command_sender
                            .send(SlaveCmd::Msg(Msg::InitiateGroup(group_id)))
                            .unwrap();
                    }
                    Log::debug("attempted to join.");
                }
            }

            if let Err(e) = msg_sender.send(IPCRes::GroupConnected(
                format!("Connected to {}", dbgroup.name).to_string(),
                dbgroup.id,
            )) {
                Log::err(&format!("Couldn't Send Signal. {e:?}"));
            }
        });

        let me = self
            .dbconn
            .get_peer_from_id(1)?
            .ok_or(DatabaseError::NotFound)?;
        let mut table = RoutingTable::new(&me.address);
        self.fill_routing_table(&mut table, dbgroup.id)?;
        // Inserting group in memory
        self.groups
            .write()
            .unwrap()
            .insert(dbgroup.id, (group, table));
        Ok(())
    }

    /// # Errors
    /// # Panics
    fn send_msg(&self, grp: &mut MlsGroup, msg: &Msg) -> Result<(), Box<dyn Error>> {
        Log::debug("Send message called");
        let members = grp.get_members()?;
        for m in &members {
            let msg = msg.clone();
            // fanning out to connected active members
            let Some(peer) = self.dbconn.get_peer_from_addr(m)? else {
                Log::err("Could not get targetted member.");
                continue;
            };
            if peer.id == 1 {
                continue;
            }
            if let Ok(peers) = self.peers.read()
                && let Some(peer) = peers.get(&peer.id)
            {
                Log::debug(&format!("needed peer: {}", peer.id));
                peer.command_sender.send(SlaveCmd::Msg(msg))?;
            } else {
                // sending command to the workers to connect the missing peer
                self.worker_sender.send(IPCCmd::Connect(peer.id))?;
                Log::err(&format!("Targetted Peer (id: {}) not found", peer.id));
            }
        }
        Ok(())
    }

    fn send_commit(
        &self,
        grp: &mut MlsGroup,
        commit: &MlsMessageOut,
    ) -> Result<(), Box<dyn Error>> {
        let msg = Msg::GroupAction(grp.group_id().to_vec(), commit.tls_serialize_detached()?);
        self.send_msg(grp, &msg)?;
        Ok(())
    }

    fn send_custom(&self, grp: &mut MlsGroup, cmsg: CustomMsg) -> Result<(), Box<dyn Error>> {
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&self.identity_key);
        let msg = grp.create_message(&self.provider, &signer, &to_bytes(cmsg)?)?;
        let msg_des = msg.tls_serialize_detached()?;
        let group_id = grp.group_id().to_vec();
        let msg = Msg::GroupAction(group_id.clone(), msg_des);
        self.send_msg(grp, &msg)?;
        Ok(())
    }

    /// Sends a text message to chosen group
    /// # Errors
    pub fn send_text(&self, grp: &mut MlsGroup, text: &str) -> Result<(), Box<dyn Error>> {
        let text_wrapper = CustomMsg::Text(String::from(text));
        self.send_custom(grp, text_wrapper)?;
        let group_id = grp.group_id().to_vec();
        let dbgrp = self.dbconn.get_group_by_group_id(&group_id)?;
        let chat = GroupChat {
            id: 0,
            group_id: dbgrp.id,
            data: text.into(),
            sender_id: 1,
            time: String::new(),
        };
        self.dbconn.insert_group_chat(chat)?;
        Ok(())
    }

    /// Remove member from a group
    /// # Errors
    pub fn remove_member(
        &self,
        grp: &mut MlsGroup,
        rt_table: &mut RoutingTable,
        peer_idx: u16,
    ) -> Result<(), Box<dyn Error>> {
        let peer = self
            .dbconn
            .get_peer_from_id(peer_idx)?
            .ok_or(DatabaseError::NotFound)?;
        let dbgrp = self
            .dbconn
            .get_group_by_group_id(&grp.group_id().to_vec())?;
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&self.identity_key);
        // sending remove from group
        self.send_custom(
            grp,
            CustomMsg::RemoveFromGroup(grp.group_id().to_vec(), peer.address),
        )?;
        let commit = grp.remove_member(&peer, &self.provider, &signer)?;
        self.send_commit(grp, &commit)?;
        self.dbconn.remove_member(peer.id, dbgrp.id)?;
        rt_table.remove_peer(&NodeId::from(peer.address));
        Ok(())
    }

    /// Promote a member to admin in a group
    /// # Errors
    pub fn promote_member(&self, grp: &mut MlsGroup, peer_id: u16) -> Result<(), Box<dyn Error>> {
        let peer = self
            .dbconn
            .get_peer_from_id(peer_id)?
            .ok_or(DatabaseError::NotFound)?;
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&self.identity_key);
        let commit = grp.promote_to_admin(&peer, &self.provider, &signer)?;
        self.send_commit(grp, &commit)?;
        grp.merge_pending_commit(&self.provider)?;
        let dbgroup = self
            .dbconn
            .get_group_by_group_id(&grp.group_id().to_vec())?;
        self.dbconn.promote_member(peer_id, dbgroup.id)?;
        Ok(())
    }

    /// Demote a member from admin in a group
    /// # Errors
    pub fn demote_member(&self, grp: &mut MlsGroup, peer_id: u16) -> Result<(), Box<dyn Error>> {
        let peer = self
            .dbconn
            .get_peer_from_id(peer_id)?
            .ok_or(DatabaseError::NotFound)?;
        let (signer, _, _) = MlsGroup::signer_from_expanded_key(&self.identity_key);
        let commit = grp.demote_to_member(&peer, &self.provider, &signer)?;
        self.send_commit(grp, &commit)?;
        grp.merge_pending_commit(&self.provider)?;
        let dbgroup = self
            .dbconn
            .get_group_by_group_id(&grp.group_id().to_vec())?;
        self.dbconn.demote_member(peer_id, dbgroup.id)?;
        Ok(())
    }

    /// Gets the members to connect to connect a group via mesh network
    /// # Errors
    /// # Panics
    pub fn get_connecting_members(&mut self, group_idx: u16) -> Result<Vec<Peer>, Box<dyn Error>> {
        let mut candidates = vec![];
        let active_members = &self.peers;
        let mut all_members = self.dbconn.list_members(group_idx)?;

        let me = self
            .dbconn
            .get_peer_from_id(1)?
            .ok_or("Local peer not found in DB")?;
        let self_nodeid = NodeId::from(me.address);

        // Sort by XOR distance to local node
        all_members.sort_by(|a, b| {
            let dist_a = self_nodeid.distance(&NodeId::from(a.0.address));
            let dist_b = self_nodeid.distance(&NodeId::from(b.0.address));
            dist_a.cmp(&dist_b)
        });

        let current_active = active_members.read().unwrap();
        let current_active_ids: HashSet<u16> = current_active
            .iter()
            .filter(|(_, slave)| all_members.iter().any(|x| x.0.id == slave.id))
            .map(|(id, _)| *id)
            .collect();

        if current_active_ids.len() >= CONSISTENT_CONNECTION_LIMIT
            || current_active_ids.len() == all_members.len()
        {
            return Ok(candidates);
        }

        let needed = CONSISTENT_CONNECTION_LIMIT.saturating_sub(current_active_ids.len());

        for (peer, _is_admin) in all_members {
            if current_active_ids.contains(&peer.id) || peer.id == 1 {
                continue;
            }

            let peer_nodeid = NodeId::from(peer.address);

            // Deterministic check: Prevent double-dialing.
            // If our ID is greater, we only dial if we have zero active connections (bootstrap fallback).
            if self_nodeid < peer_nodeid || current_active_ids.is_empty() {
                candidates.push(peer);
            }

            if candidates.len() >= needed {
                break;
            }
        }

        Ok(candidates)
    }

    /// # Errors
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
}
