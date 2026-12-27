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
    shortcut_frame: Option<u64>,
    recording_clock: Option<(u32, u8, Instant)>,
    lines: VecDeque<String>,
    last_send: Option<Instant>,
    hint: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ChatStage {
    Lobby,
    Shop,
    Battle,
    Results,
}

impl ChatStage {
    pub(super) fn in_match(phase: MatchPhase, transition: bool) -> Self {
        match phase {
            MatchPhase::Finished => Self::Results,
            MatchPhase::Fighting if !transition => Self::Battle,
            _ => Self::Shop,
        }
    }

    fn plain_enter(self, unbound: bool, manual_start: bool) -> bool {
        unbound && match self {
            Self::Lobby => !manual_start,
            Self::Shop => false,
            Self::Battle | Self::Results => true,
        }
    }

    pub(super) fn recording_phase(self, paused: bool) -> Option<u8> {
        match self {
            Self::Lobby | Self::Results => None,
            _ if paused => Some(2),
            Self::Shop => Some(0),
            Self::Battle => Some(1),
        }
    }

    fn entry_rect(self, (w, h): (f32, f32)) -> graphics::Rect {
        // Between the bottom of the shop panel (94%) and the shortcut hints.
        let height = if self == Self::Lobby { 34.0 } else { 25.0 };
        graphics::Rect::new(14.0, h - 42.0, w.min(800.0) - 28.0, height)
    }
}

// During an intermission the score still belongs to the previous round.
pub(super) fn match_round(meta: &game_core::meta::MatchState) -> u32 {
    meta.shop_round().unwrap_or(meta.round)
}

fn open_requested(click: bool, shortcut: bool, enter: bool, plain_enter: bool) -> bool {
    click || shortcut || (enter && plain_enter)
}

// Transport already scopes the queue to one Steam lobby. Chat can arrive on
// either side of a round boundary. Never use the sender's clock for playback.
fn accepts_message(local: Option<u32>, sent: Option<u32>, participant: bool, rounds: u32) -> bool {
    match (local, sent) {
        (None, None) => true,
        (Some(_), Some(n)) => participant && (1..=rounds).contains(&n),
        _ => false,
    }
}

impl RoomChat {
    // Shift may be released before update(), which increments Game::frame
    // before routing input. Bind the chord to exactly that next update.
    pub(super) fn note_shortcut(&mut self, frame: u64, key: &Key, shift: bool) {
        if shift && (matches!(key, Key::Named(NamedKey::Enter))
            || matches!(key, Key::Character(c) if c == "\r"))
        {
            self.shortcut_frame = Some(frame.wrapping_add(1));
        }
    }

    pub(super) fn shortcut_at(&self, frame: u64) -> bool {
        self.shortcut_frame == Some(frame)
    }

    pub(super) fn claims_binding(&self, frame: u64, binding: local_settings::BindKey) -> bool {
        self.shortcut_at(frame)
            && binding == local_settings::BindKey::Named(local_settings::NamedBind::Enter)
    }

    pub(super) fn cancel_shortcut(&mut self) {
        self.shortcut_frame = None;
    }

    fn recording_time(&mut self, round: u32, phase: u8, now: Instant) -> u64 {
        let clock = self.recording_clock.get_or_insert((round, phase, now));
        if (clock.0, clock.1) != (round, phase) {
            *clock = (round, phase, now);
        }
        now.saturating_duration_since(clock.2).as_millis().min(u64::MAX as u128) as u64
    }
}

impl Game {
    // Capture the position already displayed locally, never the host's send
    // cursor or the highest pending frame on a client.
    fn replay_chat_at(&mut self) -> Option<(u64, &mut replay::ChatCapture)> {
        #[cfg(feature = "unified-ffa")]
        if let Some(run) = self.unified.as_mut() {
            return run.recorded_chat();
        }
        let seq = self.steam_host_ls.as_ref()?.next_seq().saturating_sub(1);
        Some((seq, &mut self.steam_replay_chat.as_mut()?.1))
    }

    fn chat_stage(&self) -> ChatStage {
        if self.steam_in_lobby {
            ChatStage::Lobby
        } else {
            ChatStage::in_match(self.meta.phase, self.shop_transition_active())
        }
    }

    fn chat_enter_available(&self, stage: ChatStage) -> bool {
        stage.plain_enter(
            self.local_settings.chat_enter_available(stage == ChatStage::Battle),
            self.steam_manual_start_pending,
        )
    }

    fn match_chat_available(&self) -> bool {
        self.steam_active()
            && !self.steam_in_lobby
            && !self.steam_rejoin_handshaking
            && (!self.steam_migrating || self.unified_active())
            && self.steam_participants.contains(&self.steam_my_id)
    }

    pub(super) fn chat_input_available(&self) -> bool {
        if self.steam_in_lobby {
            !self.room_cfg_edit && !self.steam_friend_list && !self.steam_room_clock.waiting()
        } else {
            self.match_chat_available() && !self.escape_menu && !self.pause_confirm
        }
    }

    pub(super) fn match_chat_update(&mut self, ctx: &Context) -> bool {
        if !self.match_chat_available() {
            return false;
        }
        self.room_chat_update(ctx)
    }

    pub(super) fn room_chat_update(&mut self, ctx: &Context) -> bool {
        let stage = self.chat_stage();
        let round = (!self.steam_in_lobby).then(|| match_round(&self.meta));
        // The host already knows whether publishing the notice succeeded.
        // Clients display it locally without sending member acknowledgements.
        if !cfg!(feature = "unified-ffa") && self.steam_host_ls.is_none()
            && !self.steam_replay_chat_advertised && self.frame % 30 == 0 {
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
            if self.steam_replay_chat_advertised && self.net_diag {
                eprintln!("[replay-chat] recording notice active");
            }
        }
        let capture_position = round.and_then(|round| {
            let phase = stage.recording_phase(self.steam_paused_now())?;
            let position = self.replay_chat_at()?.0;
            let phase_ms = self.lobby_chat.recording_time(round, phase, Instant::now());
            Some((phase, position, phase_ms))
        });
        let mut captured = Vec::new();
        if let Some(t) = self.steam_transport() {
            let messages = t.drain_lobby_text();
            let lines: Vec<_> = messages
                .into_iter()
                .filter(|m| accepts_message(
                    round, m.round, self.steam_participants.contains(&m.sender),
                    self.meta.config.total_rounds,
                ))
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
        if !captured.is_empty() {
            if let Some((_, chat)) = self.replay_chat_at() {
                for message in captured {
                    chat.push(message);
                }
            }
        }
        if !self.chat_input_available() {
            return false;
        }
        let pressed = |k| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(k));
        let enter = pressed(NamedKey::Enter);
        if self.lobby_chat.draft.is_none() {
            let click = ctx
                .mouse
                .button_just_pressed(ggez::input::mouse::MouseButton::Left)
                && stage.entry_rect(ui::view_size(ctx)).contains(ui::mouse_design(ctx));
            let shift = self.lobby_chat.shortcut_at(self.frame);
            if open_requested(click, shift, enter, self.chat_enter_available(stage)) {
                if self.net_diag {
                    eprintln!("[room-chat] opened round={round:?} stage={stage:?} shift={shift} click={click}");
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
        let stage = self.chat_stage();
        let r = stage.entry_rect(ui::view_size(ctx));
        let compact = self.lobby_chat.draft.is_none()
            && matches!(stage, ChatStage::Shop | ChatStage::Results);
        let cols = ((r.w - 20.0) / 18.0).floor().max(1.0) as usize;
        let mut rows = VecDeque::new();
        for message in self.lobby_chat.lines.iter().rev().take(if compact { 0 } else { 5 }) {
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
        let notice = if cfg!(feature = "unified-ffa") {
            (self.steam_in_lobby || self.lobby_chat.draft.is_some())
                .then_some("其他玩家可能在本机保存对战聊天")
        } else {
            self.steam_replay_chat_advertised.then_some("房主已启用对战聊天录制")
        };
        if let Some(notice) = notice {
            ui::text_left(
                canvas,
                ctx,
                i18n::t(notice),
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
            None if !self.chat_enter_available(stage) => {
                i18n::t("聊天 [Shift+Enter]").to_owned()
            }
            None if !self.steam_in_lobby => i18n::t("对局聊天 [Enter]").to_owned(),
            None => i18n::t("房间聊天 [Enter]").to_owned(),
        };
        if compact {
            if let Some(message) = self.lobby_chat.lines.back() {
                let preview: String = message.chars().take(cols.saturating_sub(13)).collect();
                ui::text_left(
                    canvas, ctx, &preview, 16.0, ui::theme::text(), r.x + 210.0, r.y + 3.0,
                )?;
            }
        }
        ui::text_left(
            canvas,
            ctx,
            &label,
            18.0,
            ui::theme::accent(),
            r.x + 8.0,
            r.y + (r.h - 18.0) / 2.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatStage::*;

    #[test]
    fn shift_enter_and_click_work_even_when_plain_enter_is_reserved() {
        for stage in [Lobby, Shop, Battle, Results] {
            for unbound in [false, true] {
                for manual in [false, true] {
                    let plain = stage.plain_enter(unbound, manual);
                    assert!(open_requested(false, true, false, plain));
                    assert!(open_requested(true, false, false, plain));
                    assert!(!open_requested(false, false, false, plain));
                    let expected = unbound && stage != Shop && !(stage == Lobby && manual);
                    assert_eq!(open_requested(false, false, true, plain), expected);
                }
            }
        }
    }

    #[test]
    fn shift_enter_survives_a_short_tap_only_until_the_next_update() {
        use local_settings::{BindKey, NamedBind};
        let mut chat = RoomChat::default();
        let enter = Key::Named(NamedKey::Enter);
        chat.note_shortcut(10, &enter, false);
        chat.note_shortcut(10, &Key::Named(NamedKey::Shift), true);
        assert!(!chat.shortcut_at(11));
        chat.note_shortcut(11, &enter, true);
        assert!(!chat.shortcut_at(11));
        assert!(open_requested(false, chat.shortcut_at(12), false, false));
        assert!(chat.claims_binding(12, BindKey::Named(NamedBind::Enter)));
        assert!(!chat.claims_binding(12, BindKey::Named(NamedBind::F10)));
        assert!(!chat.claims_binding(13, BindKey::Named(NamedBind::Enter)));
        assert!(!chat.shortcut_at(13));
        chat.note_shortcut(13, &Key::Character("\r".into()), true);
        chat.cancel_shortcut();
        assert!(!chat.shortcut_at(14));
    }

    #[test]
    fn frozen_shop_and_pause_use_local_capture_phase_and_keep_draft() {
        let mut chat = RoomChat {
            draft: Some("稍等".into()),
            ime_activity: true,
            lines: VecDeque::from(["早上好".into()]),
            ..RoomChat::default()
        };
        let t = Instant::now();
        for (elapsed, round, phase, transition, paused, stage, tag, offset) in [
            (0, 1, MatchPhase::Learning, false, false, Shop, 0, 0),
            (50, 1, MatchPhase::Fighting, true, false, Shop, 0, 50),
            (3050, 1, MatchPhase::Fighting, false, false, Battle, 1, 0),
            (3100, 1, MatchPhase::Fighting, false, true, Battle, 2, 0),
            (3250, 1, MatchPhase::Fighting, false, false, Battle, 1, 0),
            (6000, 2, MatchPhase::Learning, false, false, Shop, 0, 0),
            (6010, 2, MatchPhase::Learning, false, true, Shop, 2, 0),
        ] {
            let actual = ChatStage::in_match(phase, transition);
            assert_eq!(actual, stage);
            assert_eq!(actual.recording_phase(paused), Some(tag));
            assert_eq!(chat.recording_time(round, tag, t + Duration::from_millis(elapsed)), offset);
            assert_eq!(chat.draft.as_deref(), Some("稍等"));
            assert!(chat.ime_activity);
            assert_eq!(chat.lines[0], "早上好");
        }
        assert_eq!(ChatStage::in_match(MatchPhase::Finished, false), Results);
        assert_eq!(Results.recording_phase(false), None);
        assert_eq!(Lobby.recording_phase(false), None);
    }

    #[test]
    fn round_boundaries_keep_in_flight_messages_without_mixing_room_or_spectators() {
        assert!(accepts_message(None, None, false, 3));
        for (local, sent) in [(1, 1), (2, 1), (1, 2), (3, 2)] {
            assert!(accepts_message(Some(local), Some(sent), true, 3));
            assert!(!accepts_message(Some(local), Some(sent), false, 3));
        }
        assert!(!accepts_message(None, Some(1), true, 3));
        for sent in [None, Some(0), Some(4), Some(u32::MAX)] {
            assert!(!accepts_message(Some(1), sent, true, 3));
        }
    }

    #[test]
    fn chat_strip_fits_below_shop_and_above_keyboard_hints() {
        for w in [960.0, 1280.0, 1680.0] {
            let r = Shop.entry_rect((w, ui::UI_H));
            assert!(r.y > ui::UI_H * 0.94 && r.y + r.h < ui::UI_H - 14.0);
            assert!(r.x >= 0.0 && r.x + r.w <= w);
        }
    }
}
