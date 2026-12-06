pub mod components;
pub mod functions;
pub mod matches;
use std::{
    error::Error,
    io::{Cursor, Stdout},
    process::Command,
    time::{Duration, Instant},
};

use bincode::config;
use conandatabase::entities::{group::DBGroup, peer::Peer, tuichat::TuiChat};
use conanprotocol::{
    comm::{
        encode,
        enums::{ipccmd::IPCCmd, ipcres::IPCRes},
    },
    config::ConanConfig,
};
use ratatui::{
    Frame, Terminal,
    layout::{Constraint, Direction, HorizontalAlignment, Layout},
    prelude::CrosstermBackend,
    text::Line,
    widgets::{Block, Borders, ListState, Padding},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::broadcast,
};

use crate::{
    components::{
        command_palette::CommandPalette, confirmation_screen::ConfirmScreen,
        group_description::GroupDescription, input::InputScreen, loading_screen::LoadingScreen,
        main_component::MainComponents, notification::Notification, welcome::WelcomeScreen,
    },
    functions::{LoadingMode, keys::Keys, tui_handler::ManageIPC},
    matches::{Mode, Screen, Tab},
};

pub struct App {
    /// Current Tab
    // pub tab: Tab,
    /// Current mode [`Mode`]
    // pub mode: Mode,
    /// Notification Feature for alerts and errors
    pub notification: Option<(String, Instant)>,
    /// Stream for Daemon to Client
    pub stream: UnixStream,
    /// Current active screen
    pub active_screen: Screen,
    /// Whether app running
    pub running: bool,
    /// List of all the contacts
    pub contacts: Vec<Peer>,
    /// List of all the groups
    pub groups: Vec<DBGroup>,
    /// Current contact
    pub contact_idx: ListState,
    /// All the Chats for the current contact/group
    pub chats: Vec<TuiChat>,
    /// Chat Buffer for writing messages
    pub chat_buf: String,
    /// Chat Scroll Option to scroll texts
    pub chat_scroll: usize,
    /// Sender for [`IPCCmd`]
    pub sender: broadcast::Sender<IPCCmd>,
    /// Receiver for [`IPCCmd`]
    pub receiver: broadcast::Receiver<IPCCmd>,
}

impl App {
    /// # Errors
    pub async fn create(config: ConanConfig) -> std::io::Result<Self> {
        let socket_path = &config.socket_path;
        let stream = if let Ok(s) = UnixStream::connect(socket_path).await {
            s
        } else {
            eprintln!("Server not started. Starting.");
            let server_bin = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("conan-server")))
                .filter(|p| p.exists())
                .unwrap_or_else(|| "conan-server".into());
            Command::new(server_bin)
                .args([
                    "-s",
                    &config.socket_path,
                    "-k",
                    &config.arti_key_store,
                    "-C",
                    &config.cache_path,
                    "-d",
                    &config.db_path,
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Ok(s) = UnixStream::connect(socket_path).await {
                    break s;
                }
            }
        };
        let (sender, receiver) = tokio::sync::broadcast::channel::<IPCCmd>(100);
        Ok(Self {
            notification: None,
            stream,
            contacts: vec![],
            groups: vec![],
            contact_idx: ListState::default(),
            chats: vec![],
            chat_buf: String::new(),
            chat_scroll: 0,
            active_screen: Screen::None {
                tab: Tab::None,
                mode: Mode::Normal,
            },
            running: true,
            sender,
            receiver,
        })
    }
    /// # Errors
    pub async fn manage_terminal(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
        userid: &str,
    ) -> Result<(), Box<dyn Error>> {
        let now = Instant::now();
        let timer = Duration::from_secs(1);
        terminal.clear()?;
        loop {
            if now.elapsed() > timer {
                break;
            }
            terminal.draw(|f| self.render_welcome(f))?;
        }
        let sender = self.sender.clone();
        tokio::spawn(async move {
            loop {
                _ = sender.send(IPCCmd::PeerList);
                tokio::time::sleep(Duration::from_millis(500)).await;
                _ = sender.send(IPCCmd::GroupList);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        let sender = self.sender.clone();
        tokio::spawn(async move {
            loop {
                _ = sender.send(IPCCmd::PingChat);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        self.active_screen = Screen::LoadingScreen {
            loading_text: "Starting Server...".into(),
            mode: LoadingMode::StartServer,
        };
        self.send(IPCCmd::StartServer).await?;
        while self.running {
            terminal.draw(|f| {
                self.set_layout(f, userid);
                self.render(f);
            })?;
            if let Ok(s) = self.receiver.try_recv() {
                match s {
                    IPCCmd::PingChat => {
                        self.update_state().await?;
                    }
                    cmd => {
                        self.send(cmd).await?;
                    }
                }
            }
            self.manage_keys().await?;
            self.manage_ipc().await?;
        }
        crossterm::terminal::disable_raw_mode()?;
        terminal.clear()?;
        Ok(())
    }

    fn set_layout(&mut self, f: &mut Frame<'_>, userid: &str) {
        let area = f.area();
        let self_addr = if let Some(c) = self.contacts.first() {
            c.address.clone()
        } else {
            String::new()
        };
        let Screen::None { tab, .. } = &self.active_screen else {
            return;
        };
        let main_block = Block::new()
            .title_top(
                Line::from(format!(" Conan - {userid} ")).alignment(HorizontalAlignment::Center),
            )
            .title_bottom(Line::from(self_addr).alignment(HorizontalAlignment::Right))
            .borders(Borders::NONE)
            .padding(Padding::new(1, 1, 0, 0));

        let inner_block = main_block.inner(area);

        let chunks = Layout::default()
            .constraints([Constraint::Min(30), Constraint::Percentage(100)])
            .spacing(1)
            .margin(1)
            .direction(Direction::Horizontal)
            .split(inner_block);
        let contact_selected = matches!(tab, Tab::Contact);
        self.render_contact_list(f, chunks[0], contact_selected);

        let chat_block = Layout::default()
            .constraints([Constraint::Percentage(100), Constraint::Min(3)])
            .direction(Direction::Vertical)
            .split(chunks[1]);

        // right chunk

        if self.contact_idx.selected().is_some() {
            self.render_chats(f, !contact_selected, chat_block[0]);
            self.render_chat_bar(f, true, chat_block[1]);
        } else {
            self.render_chats(f, !contact_selected, chunks[1]);
        }

        f.render_widget(main_block, area);
    }

    fn render(&mut self, f: &mut Frame<'_>) {
        if let Some((text, time)) = self.notification.as_ref() {
            if time.elapsed() < Duration::from_secs(2) {
                self.render_notification(f, text);
            } else {
                self.notification = None;
            }
        }
        match self.active_screen {
            Screen::None { .. } => {}
            Screen::InputScreen {
                ref input,
                ref cursor_pos,
                ref prompt,
                ..
            } => {
                self.render_input_block(f, input, prompt, cursor_pos);
            }
            Screen::LoadingScreen {
                ref loading_text, ..
            } => {
                self.render_loading_screen(f, loading_text);
            }
            Screen::ConfirmScreen {
                ref prompt,
                ref yes_selected,
                ..
            } => {
                self.render_confirmation(f, prompt, yes_selected);
            }
            Screen::CommandPalette {
                ref text,
                ref cursor_pos,
                ..
            } => {
                self.render_command_palette(f, text, cursor_pos);
            }
            Screen::GroupDescription {
                ref group_idx,
                ref selected_member,
                ref members,
                ref selected_option,
                ref options,
            } => {
                self.render_group_description(
                    f,
                    group_idx,
                    options,
                    selected_option,
                    members,
                    selected_member,
                );
            }
            Screen::ConnectionScreen { .. } => {
                todo!()
                // self.render_connection_screen(f);
            }
        }
    }

    /// # Errors
    async fn send(&mut self, cmd: IPCCmd) -> std::io::Result<()> {
        let bytes = encode(cmd);
        self.stream.write_all(&bytes).await?;
        self.stream.flush().await?;
        Ok(())
    }

    fn try_recv(&mut self) -> Result<Option<IPCRes>, Box<dyn Error>> {
        let mut buf = [0u8; 4096];
        if let Ok(n) = self.stream.try_read(&mut buf) {
            let (res, _) = bincode::decode_from_slice(&buf[..n], config::standard())?;
            return Ok(Some(res));
        }
        Ok(None)
    }

    async fn _recv(&mut self) -> Result<IPCRes, Box<dyn Error>> {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        self.stream.read_exact(cursor.get_mut()).await?;
        let (res, _) = bincode::decode_from_slice(cursor.get_ref(), config::standard())?;
        Ok(res)
    }

    /// Fetches current contact in terminal
    fn current_contact(&self) -> (bool, Option<usize>) {
        let Some(idx) = self.contact_idx.selected() else {
            return (false, None);
        };
        // Selected `Groups`
        if idx == self.contacts.len() {
            return (false, None);
        }
        let is_peer = idx < self.contacts.len();
        let idx = if is_peer {
            idx
        } else {
            idx - self.contacts.len() - 1
        };
        (is_peer, Some(idx))
    }

    /// Updates chats on screen by calling database via socket
    /// # Errors
    pub async fn update_state(&mut self) -> Result<(), Box<dyn Error>> {
        let (is_peer, idx) = self.current_contact();
        // Something is selected
        if let Some(cur_idx) = idx {
            if is_peer && let Some(peer) = self.contacts.get(cur_idx) {
                #[allow(clippy::cast_possible_truncation)]
                self.send(IPCCmd::ChatList {
                    peer_id: peer.id,
                    msg_amount: 50,
                })
                .await?;
            } else if let Some(grp) = self.groups.get(cur_idx) {
                self.send(IPCCmd::GroupInfo {
                    group_idx: grp.id,
                    msg_amount: 50,
                })
                .await?;
            }
        } else {
            // nothing is selected
            self.chats.clear();
        }
        Ok(())
    }

    fn wrap_text(&self, text: &str, max_width: usize) -> Vec<String> {
        if text.is_empty() {
            return vec![String::new()];
        }
        let mut out = Vec::new();
        let mut current = String::new();
        let mut current_len = 0usize;

        for word in text.split_whitespace() {
            let word_len = word.chars().count();
            if current_len == 0 {
                if word_len <= max_width {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    // Hard-break single tokens longer than max_width
                    for ch in word.chars() {
                        if current_len == max_width {
                            out.push(std::mem::take(&mut current));
                            current_len = 0;
                        }
                        current.push(ch);
                        current_len += 1;
                    }
                }
            } else if current_len + 1 + word_len <= max_width {
                current.push(' ');
                current.push_str(word);
                current_len += 1 + word_len;
            } else {
                out.push(std::mem::take(&mut current));
                current_len = 0;
                if word_len <= max_width {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    for ch in word.chars() {
                        if current_len == max_width {
                            out.push(std::mem::take(&mut current));
                            current_len = 0;
                        }
                        current.push(ch);
                        current_len += 1;
                    }
                }
            }
        }

        if !current.is_empty() {
            out.push(current);
        }
        if out.is_empty() {
            out.push(String::new());
        }
        out
    }
}
