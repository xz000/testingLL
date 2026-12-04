use super::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use winit::keyboard::{Key, NamedKey};

#[derive(Default)]
pub(super) struct RoomChat {
    pub(super) draft: Option<String>,
    pub(super) key_text: String,
    // Keep the composition transition until the next update consumes key edges.
    // An empty preedit can arrive before the Esc key is processed by the room.
    pub(super) ime_activity: bool,
    round: Option<u32>,
    recording_clock: Option<(u8, Instant)>,
    lines: VecDeque<String>,
    last_send: Option<Instant>,
    hint: Option<&'static str>,
}

fn entry_rect(ctx: &Context) -> graphics::Rect {
    let (w, h) = ui::view_size(ctx);
    graphics::Rect::new(14.0, h - 42.0, w.min(800.0) - 28.0, 34.0)
}

impl Game {
    fn chat_enter_available(&self, combat: bool) -> bool {
        self.local_settings.chat_enter_available(combat)
            && (combat || !self.steam_manual_start_pending)
    }

    pub(super) fn combat_chat_available(&self) -> bool {
        self.steam_active()
            && !self.steam_in_lobby
            && self.meta.phase == MatchPhase::Fighting
            && self.net_cfg == NetCfgSync::Idle
            && !self.steam_rejoin_handshaking
            && !self.steam_migrating
            && self.steam_participants.contains(&self.steam_my_id)
    }

    pub(super) fn combat_chat_update(&mut self, ctx: &Context) -> bool {
        if !self.combat_chat_available() {
            if self.lobby_chat.round.is_some() {
                self.lobby_chat = RoomChat::default();
            }
            return false;
        }
        self.room_chat_update(ctx, Some(self.meta.round))
    }

    pub(super) fn room_chat_update(&mut self, ctx: &Context, round: Option<u32>) -> bool {
        if self.lobby_chat.round != round {
            self.lobby_chat = RoomChat {
                round,
                ..RoomChat::default()
            };
        }
        if !self.steam_replay_chat_advertised && self.frame % 30 == 0 {
            self.steam_replay_chat_advertised = self
                .steam_lobby_id
                .and_then(|id| self.steam_transport().map(|transport| (id, transport)))
                .and_then(|(id, transport)| {
                    transport.matchmaking().lobby_data(
                        net_steam::steamworks::LobbyId::from_raw(id),
                        replay::CHAT_CAPTURE_LOBBY_KEY,
                    )
                })
                .as_deref()
                == Some("1");
            if self.steam_replay_chat_advertised {
                if let (Some(id), Some(transport)) = (self.steam_lobby_id, self.steam_transport()) {
                    transport.matchmaking().set_lobby_member_data(
                        net_steam::steamworks::LobbyId::from_raw(id),
                        replay::CHAT_CAPTURE_SEEN_KEY,
                        "1",
                    );
                }
                if self.net_diag {
                    eprintln!("[replay-chat] recording notice active");
                }
            }
        }
        let capture_position = if self.steam_replay_chat.is_some() && round.is_some() {
            let phase = if self.steam_paused_now() { 2 } else { 1 };
            let (clock_phase, clock_start) = self
                .lobby_chat
                .recording_clock
                .get_or_insert_with(|| (phase, Instant::now()));
            if *clock_phase != phase {
                (*clock_phase, *clock_start) = (phase, Instant::now());
            }
            let phase_ms = clock_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
            self.steam_host_ls
                .as_ref()
                .map(|host| (phase, host.next_seq().saturating_sub(1), phase_ms))
        } else {
            None
        };
        let mut captured = Vec::new();
        if let Some(t) = self.steam_transport() {
            let messages = t.drain_lobby_text();
            let lines: Vec<_> = messages
                .into_iter()
                .filter(|m| m.round == round && (round.is_none() || self.steam_participants.contains(&m.sender)))
                .map(|m| {
                    let display = t.filter_lobby_text(&m);
                    if let (Some(round), Some((phase, frame, phase_ms)), Some((text, _, _))) =
                        (round, capture_position, display.as_ref())
                    {
                        if let Some(slot) = self.steam_participants.iter()
                            .position(|&id| id == m.sender).and_then(|index| u8::try_from(index).ok())
                        {
                            captured.push(replay::RecordedMessage {
                                round, phase, slot, frame, phase_ms, text: text.clone(),
                            });
                        }
                    }
                    if self.net_diag {
                        eprintln!(
                            "[room-chat] received sender={} chars={} bytes={} round={round:?}",
                            m.sender,
                            m.text.chars().count(),
                            m.text.len()
                        );
                        if let Some((_, replaced, dictionaries_ready)) = &display {
                            eprintln!(
                                "[room-chat] filter_result sender={} dictionaries_ready={dictionaries_ready} replaced={replaced}",
                                m.sender
                            );
                        } else {
                            eprintln!("[room-chat] filter_unavailable sender={}", m.sender);
                        }
                    }
                    let name = t
                        .friends()
                        .get_friend(net_steam::steamworks::SteamId::from_raw(m.sender))
                        .name();
                    let name: String = name.chars().filter(|c| !c.is_control()).take(24).collect();
                    let name = if name.is_empty() {
                        m.sender.to_string()
                    } else {
                        name
                    };
                    let text = display
                        .map(|(text, _, _)| text)
                        .unwrap_or_else(|| i18n::t("聊天消息无法显示").to_owned());
                    format!("{name}  {text}")
                })
                .collect();
            for line in lines {
                if self.lobby_chat.lines.len() >= 64 {
                    self.lobby_chat.lines.pop_front();
                }
                self.lobby_chat.lines.push_back(line);
            }
        }
        if let Some((_, chat)) = self.steam_replay_chat.as_mut() {
            for message in captured {
                chat.push(message);
            }
        }
        if round.is_some() && (self.escape_menu || self.pause_confirm) {
            self.lobby_chat.draft = None;
            return false;
        }
        if self.room_cfg_edit || self.steam_friend_list {
            return false;
        }
        let pressed = |k| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(k));
        let enter = pressed(NamedKey::Enter);
        if self.lobby_chat.draft.is_none() {
            let click = ctx
                .mouse
                .button_just_pressed(ggez::input::mouse::MouseButton::Left)
                && entry_rect(ctx).contains(ui::mouse_design(ctx));
            if click || (enter && self.chat_enter_available(round.is_some())) {
                if self.net_diag {
                    eprintln!("[room-chat] opened round={round:?}");
                }
                self.lobby_chat.draft = Some(String::new());
                self.ime_shortcuts = ImeShortcutInput::default();
                self.lobby_chat.hint = None;
                self.lobby_chat.key_text.clear();
                return true;
            }
            return false;
        }
        let committed = ime_commit_suppresses_ascii(self.frame, self.last_ime_commit_frame);
        let chat = &mut self.lobby_chat;
        let ime_activity = std::mem::take(&mut chat.ime_activity);
        let Some(draft) = chat.draft.as_mut() else {
            return false;
        };
        if !self.ime_composing && !committed && !ime_activity {
            append_text_limited(draft, &chat.key_text, net_steam::lobby_chat::MAX_TEXT_CHARS);
        }
        chat.key_text.clear();
        if self.ime_composing || committed || ime_activity {
            return true;
        }
        if pressed(NamedKey::Escape) {
            chat.draft = None;
        } else if pressed(NamedKey::Backspace) {
            draft.pop();
        } else if enter {
            if draft.trim().is_empty() {
                chat.draft = None;
            } else if chat
                .last_send
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
            {
                chat.hint = Some("请稍后发送");
                if self.net_diag {
                    eprintln!("[room-chat] rate_limited");
                }
            } else {
                let msg = draft.trim().to_owned();
                if self
                    .steam_transport()
                    .is_some_and(|t| t.send_lobby_text(&msg, round))
                {
                    self.lobby_chat.last_send = Some(Instant::now());
                    self.lobby_chat.draft = None;
                    self.lobby_chat.hint = None;
                } else {
                    self.lobby_chat.hint = Some("发送失败");
                }
            }
        }
        true
    }

    pub(super) fn draw_room_chat(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let r = entry_rect(ctx);
        let cols = ((r.w - 20.0) / 18.0).floor().max(1.0) as usize;
        let mut rows = VecDeque::new();
        for message in self.lobby_chat.lines.iter().rev() {
            let chars: Vec<_> = message.chars().collect();
            for part in chars.chunks(cols).rev() {
                rows.push_front(part.iter().collect::<String>());
                if rows.len() == 5 {
                    break;
                }
            }
            if rows.len() == 5 {
                break;
            }
        }
        let h = rows.len() as f32 * 21.0;
        let panel = graphics::Rect::new(r.x, r.y - h, r.w, r.h + h);
        if self.steam_replay_chat_advertised {
            ui::text_left(
                canvas,
                ctx,
                i18n::t("房主已启用对战聊天录制"),
                16.0,
                ui::theme::accent(),
                r.x + 8.0,
                panel.y - 21.0,
            )?;
        }
        let bg = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            panel,
            Color::from_rgba(18, 22, 34, 225),
        )?;
        canvas.draw(&bg, graphics::DrawParam::default());
        for (i, line) in rows.iter().enumerate() {
            ui::text_left(
                canvas,
                ctx,
                line,
                17.0,
                ui::theme::text(),
                r.x + 8.0,
                panel.y + 21.0 * i as f32,
            )?;
        }
        let label = match &self.lobby_chat.draft {
            Some(text) => {
                let tail: Vec<_> = text.chars().rev().take(cols.saturating_sub(10)).collect();
                format!(
                    "{}  {}▏",
                    i18n::t(self.lobby_chat.hint.unwrap_or("房间聊天")),
                    tail.into_iter().rev().collect::<String>()
                )
            }
            None if !self.chat_enter_available(!self.steam_in_lobby) => {
                i18n::t("点击聊天").to_owned()
            }
            None if !self.steam_in_lobby => i18n::t("对局聊天 [Enter]").to_owned(),
            None => i18n::t("房间聊天 [Enter]").to_owned(),
        };
        ui::text_left(
            canvas,
            ctx,
            &label,
            18.0,
            ui::theme::accent(),
            r.x + 8.0,
            r.y + 6.0,
        )
    }
}
