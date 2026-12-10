use ratatui::{
    Frame,
    layout::{Constraint, Direction, HorizontalAlignment, Layout, Rect},
    style::{Color, Style},
    symbols::border,
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListDirection, ListItem},
};

use crate::{
    App,
    matches::{Mode, Screen, Tab},
};

pub trait MainComponents {
    fn render_main_screen(&mut self, f: &mut Frame<'_>, area: Rect);
    fn render_chats(&mut self, f: &mut Frame<'_>, selected: bool, area: Rect);
    fn render_chat_bar(
        &mut self,
        f: &mut Frame<'_>,
        selected: bool,
        area: Rect,
        wrapped_lines: &[String],
    );
    fn render_contact_list(&mut self, f: &mut Frame<'_>, selected: bool, area: Rect);
}

impl MainComponents for App {
    fn render_main_screen(&mut self, f: &mut Frame<'_>, area: Rect) {
        let Screen::None { tab, .. } = &self.active_screen else {
            return;
        };
        let tab = tab.clone();
        let chunks = Layout::default()
            .constraints([Constraint::Min(30), Constraint::Percentage(100)])
            .spacing(1)
            .margin(1)
            .direction(Direction::Horizontal)
            .split(area);
        self.render_contact_list(f, matches!(tab, Tab::Contact), chunks[0]);

        // Inner width of the chat bar minus left and right border width
        let bar_inner_width = chunks[1].width.saturating_sub(2).max(1) as usize;
        let wrapped_lines = Self::wrap_text(&self.chat_buf, bar_inner_width);

        // +2 for top and bottom borders
        let max_bar_height = chunks[1].height.saturating_sub(4).max(3);
        #[allow(clippy::cast_possible_truncation)]
        let bar_height = (wrapped_lines.len() as u16 + 2).clamp(3, max_bar_height);

        let chat_block = Layout::default()
            .constraints([
                Constraint::Percentage(100),
                // Adding 2 for spacing top & bottom
                Constraint::Min(bar_height),
            ])
            .direction(Direction::Vertical)
            .split(chunks[1]);

        let chat_selected = matches!(tab, Tab::Chat);
        if self.contact_idx.selected().is_some() {
            self.render_chats(f, chat_selected, chat_block[0]);
            self.render_chat_bar(f, chat_selected, chat_block[1], &wrapped_lines);
        } else {
            self.render_chats(f, chat_selected, chunks[1]);
        }
    }

    fn render_chat_bar(
        &mut self,
        f: &mut Frame<'_>,
        selected: bool,
        area: Rect,
        wrapped_lines: &[String],
    ) {
        let chat_style = if selected {
            Style::new().light_blue()
        } else {
            Style::default()
        };

        let bar_block = Block::new()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .style(chat_style);

        let line_area = bar_block.inner(area);
        let visible_h = line_area.height.max(1) as usize;
        let scroll_y = wrapped_lines.len().saturating_sub(visible_h);

        let list = List::new(
            wrapped_lines
                .iter()
                .cloned()
                .map(Line::from)
                .collect::<Vec<_>>(),
        )
        .scroll_padding(scroll_y);

        if let Screen::None {
            mode: Mode::Insert { cursor_pos },
            ..
        } = &self.active_screen
        {
            let inner_w = line_area.width.max(1) as usize;
            let char_idx = (*cursor_pos).min(self.chat_buf.chars().count());
            let prefix: String = self.chat_buf.chars().take(char_idx).collect();
            let prefix_lines = Self::wrap_text(&prefix, inner_w);
            let row = prefix_lines
                .len()
                .saturating_sub(1)
                .saturating_sub(scroll_y);
            let col = prefix_lines.last().map_or(0, |l| l.chars().count());

            #[allow(clippy::cast_possible_truncation)]
            let cx = line_area.x.saturating_add(col as u16);
            #[allow(clippy::cast_possible_truncation)]
            let cy = line_area.y.saturating_add(row as u16);
            f.set_cursor_position((cx, cy));
        }

        f.render_widget(list, line_area);
        f.render_widget(bar_block, area);
    }

    fn render_chats(&mut self, f: &mut Frame<'_>, selected: bool, area: Rect) {
        let chat_style = if selected {
            Style::new().light_blue()
        } else {
            Style::default()
        };
        let chat_block = Block::new()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .title_top(Line::from(" Chat ").alignment(HorizontalAlignment::Center))
            .border_style(chat_style);
        let inner_area = chat_block.inner(area);

        f.render_widget(chat_block, area);

        if self.contact_idx.selected().is_none() {
            let line = Line::from("Select Contact to Start Chatting...").centered();
            f.render_widget(line, inner_area);
            return;
        }

        let wrap_width = inner_area.width.max(1) as usize;
        let items: Vec<ListItem<'_>> = self
            .chats
            .iter()
            .map(|c| {
                let style = if &c.sender_name == "Me" {
                    Style::new().green()
                } else {
                    Style::new().cyan()
                };
                let time = &c.time[11..16];
                let prefix = format!("{time} {}: ", c.sender_name);
                let body_width = wrap_width.saturating_sub(prefix.len()).max(1);

                let mut wrapped_chunks = Self::wrap_text(&c.data, body_width).into_iter();
                let first_chunk = wrapped_chunks.next().unwrap_or_default();

                let mut lines = vec![Line::from(vec![
                    Span::styled(format!("{time} "), Style::new().dark_gray()),
                    Span::styled(format!("{}: ", c.sender_name), style),
                    Span::raw(first_chunk),
                ])];

                // Indent continuation lines to align under c.data rather than under the timestamp
                let indent = " ".repeat(prefix.chars().count());
                for chunk in wrapped_chunks {
                    lines.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::raw(chunk),
                    ]));
                }

                ListItem::new(Text::from(lines))
            })
            .collect();

        let visible_height = inner_area.height as usize;
        let max_scroll = items.len().saturating_sub(visible_height);
        let scroll = self.chat_scroll.min(max_scroll);
        self.chat_scroll = scroll;

        // Accumulate wrapped row heights so multi-line messages don't exceed inner_area.height
        let mut used_rows = 0usize;
        let visible_items: Vec<ListItem<'_>> = items
            .into_iter()
            .skip(scroll)
            .take_while(|item| {
                let h = item.height();
                if used_rows + h > visible_height && used_rows > 0 {
                    return false;
                }
                used_rows += h;
                true
            })
            .collect();

        let list = List::new(visible_items).direction(ListDirection::BottomToTop);
        f.render_widget(list, inner_area);
    }

    fn render_contact_list(&mut self, f: &mut Frame<'_>, selected: bool, area: Rect) {
        let left_block = Block::new()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .title_top(" Contact ");

        let contact_style = if selected {
            Style::new().light_blue()
        } else {
            Style::default()
        };
        let mut list_items = self
            .contacts
            .iter()
            .map(|i| {
                ListItem::new(i.name.clone()).style(if i.connected {
                    Style::new().green()
                } else {
                    Style::new().white()
                })
            })
            .collect::<Vec<_>>();

        let group_items = self
            .groups
            .iter()
            .map(|i| {
                ListItem::new(i.name.clone()).style(if i.connected {
                    Style::new().green()
                } else {
                    Style::new().white()
                })
            })
            .collect::<Vec<_>>();

        if !self.groups.is_empty() {
            list_items.push(ListItem::new("Groups"));
        }
        list_items.extend(group_items);

        let contact_list = List::new(list_items)
            .block(left_block)
            .style(contact_style)
            .highlight_style(Style::default().bg(Color::LightBlue));

        f.render_stateful_widget(contact_list, area, &mut self.contact_idx);
    }
}
