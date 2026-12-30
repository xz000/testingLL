//! Only the current room's host gets a draft. Viewers always read the live lobby data.
use crate::settings_ui::{Group, RoomMeta, SettingId};
use game_core::meta::MatchConfig;
use net_steam::lobby::{LobbyPlayerTable, SteamID};
use winit::keyboard::{Key, NamedKey};

/// Navigate on the press itself. Polling held keys once per redraw can miss
/// the tab switch and apply subsequent edits to a row on the previous tab.
pub(crate) fn navigate(group: &mut Group, row: &mut usize, key: &Key) {
    match key {
        Key::Character(text) if text.len() == 1 => {
            let letter = char::from(text.as_bytes()[0]).to_ascii_lowercase();
            if let Some(tab) = Group::ALL.into_iter().find(|g| g.hotkey() == letter) {
                *group = tab;
                *row = 0;
            }
        }
        Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) => {
            let count = SettingId::rows(*group).len();
            if count > 0 {
                let delta = if *key == Key::Named(NamedKey::ArrowUp) { count - 1 } else { 1 };
                *row = (*row + delta) % count;
            }
        }
        _ => {}
    }
}

/// LobbyPlayerTable always supplies slot zero, even if its caller's old
/// P2P host has left. Wait for a consistent membership view before building it.
pub(crate) fn waiting_table(owner: u64, me: u64, members: Vec<u64>) -> Option<LobbyPlayerTable> {
    if members.len() > crate::STEAM_MAX_PLAYERS as usize
        || !members.contains(&me)
        || !members.contains(&owner)
        || members.iter().enumerate().any(|(i, id)| *id == 0 || members[..i].contains(id))
    {
        return None;
    }
    Some(LobbyPlayerTable::new(SteamID(owner), members.into_iter().map(SteamID).collect()))
}

pub(crate) enum JoinRole {
    Inherit(LobbyPlayerTable),
    Follow(u64),
}

/// Called after admission and protocol checks. A join can complete after the
/// creator leaves. Owning a lobby never grants authority over a running match.
pub(crate) fn join_role(
    owner: u64,
    me: u64,
    members: Vec<u64>,
    history: Option<&crate::rejoin::RejoinSession>,
) -> Option<JoinRole> {
    if let Some(history) = history {
        if history.my_steam_id != me {
            return None;
        }
        return history.recovery_host(owner, &members).map(JoinRole::Follow);
    }
    let table = waiting_table(owner, me, members)?;
    Some(if owner == me { JoinRole::Inherit(table) } else { JoinRole::Follow(owner) })
}

/// Ownership transfer must not turn the number currently present into the
/// room's start threshold. Use the Steam limit, even when not all seats are full.
pub(crate) fn room_capacity(limit: u32, present: usize) -> usize {
    (limit as usize).max(present).clamp(2, crate::STEAM_MAX_PLAYERS as usize)
}

/// Local full/host countdown or the underfull host's manual countdown at a client.
pub(crate) fn countdown_locked(active: bool, remaining: f32, manual_ms: u16) -> bool {
    let limit = crate::STEAM_COUNTDOWN_LOCK_SECS;
    (active && remaining <= limit) || (manual_ms > 0 && f32::from(manual_ms) / 1000.0 <= limit)
}

/// The host's last roster can predate our cancellation. Discard both timer
/// sources until another roster arrives. Only frame zero starts a unified game.
pub(crate) fn client_countdown_sources(
    unified: bool,
    local_ready: bool,
    all_ready: bool,
    manual_ms: u16,
) -> (bool, u16) {
    if unified && !local_ready { (false, 0) } else { (all_ready, manual_ms) }
}

/// Only the UI is locked in the last two seconds. A unified host can still
/// cancel the opening, e.g. if a participant leaves. No roster packet this
/// update means the caller passes the last known value, not a cancellation.
pub(crate) fn client_full_countdown(
    previous: Option<f32>,
    all_ready: bool,
    unified: bool,
    dt: f64,
) -> Option<f32> {
    // Legacy rooms may enter configuration on their local countdown fallback.
    let legacy_finish = !unified && previous.is_some_and(|s| countdown_locked(true, s, 0));
    if !all_ready && !legacy_finish {
        return None;
    }
    let remaining = previous.unwrap_or(crate::STEAM_READY_COUNTDOWN_SECS);
    Some((remaining - dt.clamp(0.0, 0.25) as f32).max(0.0))
}

pub(crate) fn editable_lobby(lobby: Option<u64>, host: bool, locked: bool) -> Option<u64> {
    lobby.filter(|_| host && !locked)
}

pub(crate) fn read_room_meta(meta: &mut RoomMeta, t: &net_steam::SteamTransport, lid: u64) {
    let mm = t.matchmaking();
    let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
    sync_room_meta(
        meta,
        mm.lobby_data(lobby, net_steam::session::ROOM_NAME_KEY),
        mm.lobby_data(lobby, net_steam::session::ROOM_NOTE_KEY),
        mm.lobby_member_limit(lobby),
    );
}

/// LobbyData 是当前值。steamworks 0.13.1 将空文本也返回为 None。
/// 沿用旧文本会让新房主把已删除的备注或上个房间的草稿写回大厅。
pub(crate) fn sync_room_meta(
    meta: &mut RoomMeta,
    name: Option<String>,
    note: Option<String>,
    limit: Option<usize>,
) {
    meta.name = name.unwrap_or_default();
    meta.note = note.unwrap_or_default();
    // 人数上限不能通过留空删除，暂未读到时保留本房间的容量。
    if let Some(limit) = limit {
        meta.player_limit = limit.clamp(2, crate::STEAM_MAX_PLAYERS as usize) as u32;
    }
}

/// Cache for the current lobby only. A fallback is local display data, never
/// proof that the host has published rules or authorized a match start.
#[derive(Default)]
pub(crate) struct RoomRules {
    applied: Option<String>,
    // 仅用于本地偏好。接管不改变建房来源，也不能借此判定网络权限。
    created_here: bool,
}

impl RoomRules {
    pub(crate) fn published(encoded: String) -> Self {
        Self {
            applied: Some(encoded),
            created_here: true,
        }
    }

    pub(crate) fn remember(&self, local: &mut crate::local_settings::LocalSettings, cfg: &MatchConfig) -> bool {
        self.created_here && local.remember_own_rules(cfg)
    }

    pub(crate) fn has_rules(&self) -> bool {
        self.applied.is_some()
    }

    #[cfg(feature = "unified-ffa")]
    pub(crate) fn applied(&self) -> Option<&str> {
        self.applied.as_deref()
    }

    pub(crate) fn join(&mut self, encoded: Option<String>, fallback: MatchConfig) -> MatchConfig {
        *self = Self::default();
        encoded.and_then(|s| self.update(s)).unwrap_or(fallback)
    }

    /// A change invalidates the previous vote, even when the client is
    /// about to take over and won't run another client-side room update.
    pub(crate) fn refresh(&mut self, encoded: Option<String>, ready: &mut bool) -> Option<MatchConfig> {
        let cfg = self.update(encoded?)?;
        *ready = false;
        Some(cfg)
    }

    pub(crate) fn update(&mut self, encoded: String) -> Option<MatchConfig> {
        if self.applied.as_ref() == Some(&encoded) {
            return None;
        }
        let cfg = MatchConfig::from_meta_string(&encoded)?;
        self.applied = Some(encoded);
        Some(cfg)
    }
}

#[derive(Default)]
pub(crate) struct RoomEdits {
    draft: Option<(u64, MatchConfig, RoomMeta)>,
}

impl RoomEdits {
    pub(crate) fn open(&mut self, hosted: Option<u64>, cfg: &MatchConfig, room: &RoomMeta) {
        self.draft = hosted.map(|id| (id, cfg.clone(), room.clone()));
    }

    pub(crate) fn view(&self, hosted: Option<u64>) -> Option<(&MatchConfig, &RoomMeta)> {
        let (id, cfg, room) = self.draft.as_ref()?;
        (Some(*id) == hosted).then_some((cfg, room))
    }

    pub(crate) fn edit(
        &mut self,
        hosted: Option<u64>,
    ) -> Option<(&mut MatchConfig, &mut RoomMeta)> {
        let (id, cfg, room) = self.draft.as_mut()?;
        (Some(*id) == hosted).then_some((cfg, room))
    }

    /// Consume even an invalidated draft. Closing a viewer must never restore an older snapshot.
    pub(crate) fn save(
        &mut self,
        hosted: Option<u64>,
        live: &mut MatchConfig,
        meta: &mut RoomMeta,
    ) -> bool {
        let Some((id, cfg, room)) = self.draft.take() else {
            return false;
        };
        if Some(id) != hosted {
            return false;
        }
        *live = cfg;
        *meta = room;
        true
    }

    pub(crate) fn discard(&mut self) {
        self.draft = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleared_room_note_stays_empty_in_next_owners_draft() {
        let mut meta = RoomMeta::default();
        let cfg = MatchConfig::default();
        sync_room_meta(&mut meta, Some("room".into()), Some("241".into()), Some(5));
        assert_eq!(meta.note, "241");
        // steamworks 0.13.1 lobby_data returns None for empty strings.
        sync_room_meta(&mut meta, Some("room".into()), None, None);
        let mut edits = RoomEdits::default();
        edits.open(Some(71), &cfg, &meta);
        let inherited = edits.view(Some(71)).unwrap().1;
        assert_eq!(inherited.note, "");
        assert_eq!(inherited.name, "room");
        assert_eq!(inherited.player_limit, 5);
    }

    #[test]
    fn missing_room_text_cannot_display_cancelled_creation_draft() {
        let mut meta = RoomMeta { name: "draft".into(), note: "local".into(), player_limit: 3 };
        sync_room_meta(&mut meta, None, None, Some(4));
        assert_eq!(meta, RoomMeta { player_limit: 4, ..Default::default() });
        sync_room_meta(&mut meta, Some("host".into()), Some("new".into()), None);
        assert_eq!((meta.name.as_str(), meta.note.as_str(), meta.player_limit), ("host", "new", 4));
    }

    #[test]
    fn room_tab_tap_and_two_down_presses_survive_a_single_redraw() {
        let mut keyboard = ggez::input::keyboard::KeyboardContext::new();
        let mut group = Group::Gameplay;
        let mut row = 7;
        assert_eq!(SettingId::rows(group)[row], SettingId::ShrinkTotalSecs);
        let tab = Key::Character("a".into());
        let down = Key::Named(NamedKey::ArrowDown);
        for key in [&tab, &down, &down] {
            keyboard.pressed_logical_keys.insert(key.clone());
            navigate(&mut group, &mut row, key);
            keyboard.pressed_logical_keys.remove(key);
        }
        // A held-key poll now loses the tab. Two subsequent downs in the old
        // nine-row tab wrap from ShrinkTotalSecs to DamageMult.
        assert!(!keyboard.is_logical_key_just_pressed(&tab));
        let old = SettingId::rows(Group::Gameplay);
        assert_eq!(old[(7 + 2) % old.len()], SettingId::DamageMult);
        assert_eq!(SettingId::rows(group)[row], SettingId::TotalRounds);
    }

    #[test]
    fn room_navigation_wraps_within_each_tab_and_ignores_other_keys() {
        let (mut group, mut row) = (Group::Room, 2);
        for tab in Group::ALL {
            let key = tab.hotkey().to_ascii_uppercase().to_string();
            navigate(&mut group, &mut row, &Key::Character(key.into()));
            assert_eq!((group, row), (tab, 0));
            navigate(&mut group, &mut row, &Key::Named(NamedKey::ArrowUp));
            let last = SettingId::rows(tab).len() - 1;
            for key in [Key::Character("y".into()), Key::Named(NamedKey::Process), Key::Named(NamedKey::Enter)] {
                navigate(&mut group, &mut row, &key);
                assert_eq!((group, row), (tab, last));
            }
            navigate(&mut group, &mut row, &Key::Named(NamedKey::ArrowDown));
            assert_eq!((group, row), (tab, 0));
        }
    }

    #[test]
    fn room_preset_survives_visiting_another_host_and_inheriting_the_lobby() {
        use crate::local_settings::{parse, serialize, LocalSettings};
        let mut local = LocalSettings::default();
        let defaults = MatchConfig::default();
        let mine = MatchConfig { starting_gold: 25, ..defaults.clone() };
        let theirs = MatchConfig {
            total_rounds: 1, first_round_time_secs: 18.0, shrink_delay_secs: 1.0,
            shrink_total_secs: 14.0, ice_mode: 0, ..defaults.clone()
        };
        let mut room = RoomRules::published(mine.to_meta_string());
        assert!(!room.remember(&mut local, &mine));
        local.set_remember_room_rules(true);
        assert!(room.remember(&mut local, &mine));
        let joined = room.join(Some(theirs.to_meta_string()), defaults.clone());
        assert_eq!(joined, theirs);
        // A viewer becoming host can edit this room, but didn't create it.
        let mut edited = joined;
        edited.starting_gold += 1;
        assert!(!room.remember(&mut local, &edited));
        assert_eq!(parse(&serialize(&local)).new_room_rules(&defaults), mine);
        local.set_remember_room_rules(false);
        assert_eq!(local.new_room_rules(&defaults), defaults);
        assert_eq!(room.applied, Some(theirs.to_meta_string()));
    }

    #[test]
    fn room_preset_cancel_or_failed_join_does_not_save_a_draft() {
        let defaults = MatchConfig { base_regen: 1.5, ..Default::default() };
        let mut local = crate::local_settings::LocalSettings::default();
        local.set_remember_room_rules(true);
        let mut draft = local.new_room_rules(&defaults);
        draft.total_rounds = 12;
        assert_eq!(local.new_room_rules(&defaults), defaults);
        let mut room = RoomRules::published(draft.to_meta_string());
        room.join(None, defaults.clone());
        assert!(!room.remember(&mut local, &draft));
        assert_eq!(local.new_room_rules(&defaults), defaults);
    }

    #[test]
    fn entering_as_the_new_owner_never_follows_oneself() {
        for ids in [vec![20], vec![30, 20]] {
            let Some(JoinRole::Inherit(table)) = join_role(20, 20, ids.clone(), None) else {
                panic!("owner at LobbyEnter must inherit the waiting room");
            };
            assert_eq!(table.slot_of(SteamID(20)), Some(0));
            assert_eq!(table.total_players(), ids.len());
            assert_eq!(room_capacity(4, table.total_players()), 4);
        }
        assert!(matches!(join_role(20, 30, vec![30, 20], None), Some(JoinRole::Follow(20))));
    }

    #[test]
    fn rejoining_as_lobby_owner_is_not_a_waiting_room_takeover() {
        let ticket = crate::rejoin::RejoinSession {
            lobby_id: 42, my_steam_id: 20, participants: vec![10, 20, 30], host_id: 10,
            match_key: net_steam::session::MATCH_VALUE.to_string(),
            protocol_version: game_core::PROTOCOL_VERSION, saved_at_unix: 100,
            in_match: true, ended: false, round: 1, room_name: String::new(),
        };
        let active = Some("10,10,20,30");
        assert!(!crate::steam::allows_room_entry(active, 42, 20, None, 101, Some(10)));
        assert!(crate::steam::allows_room_entry(active, 42, 20, Some(&ticket), 101, Some(10)));
        let role = |owner, me| join_role(owner, me, vec![10, 20, 30, 99], Some(&ticket));
        assert!(role(20, 20).is_none());
        assert!(role(30, 30).is_none());
        assert!(matches!(role(30, 20), Some(JoinRole::Follow(30))));
        assert!(matches!(role(99, 20), Some(JoinRole::Follow(10))));
    }

    #[test]
    fn inconsistent_entry_cannot_create_a_host_or_follow_an_invalid_owner() {
        for (owner, members) in [(0, vec![20]), (10, vec![20]), (20, vec![10]), (20, vec![20, 20])] {
            assert!(join_role(owner, 20, members, None).is_none());
        }
    }

    #[test]
    fn handoff_keeps_the_vote_only_for_the_same_applied_rules() {
        let mut room = RoomRules::default();
        let old = MatchConfig::default();
        let new = MatchConfig { starting_gold: old.starting_gold + 1, ..old.clone() };
        room.join(Some(old.to_meta_string()), old.clone());
        let mut ready = true;
        for meta in [Some(old.to_meta_string()), None, Some("truncated".into())] {
            assert!(room.refresh(meta, &mut ready).is_none());
            assert!(ready);
            assert_eq!(room.applied, Some(old.to_meta_string()));
        }
        assert_eq!(room.refresh(Some(new.to_meta_string()), &mut ready), Some(new.clone()));
        assert!(!ready);
        assert_eq!(room.applied, Some(new.to_meta_string()));
        ready = true;
        assert!(room.refresh(Some(new.to_meta_string()), &mut ready).is_none());
        assert!(ready);
    }

    #[test]
    fn departed_host_must_not_inflate_a_refilled_room() {
        let ids = vec![30, 20];
        // The old P2P endpoint is still A while Steam already has B and C.
        assert!(waiting_table(10, 20, ids.clone()).is_none());
        let current = waiting_table(20, 20, ids).unwrap();
        assert_eq!(current.slot_of(SteamID(10)), None);
        assert_eq!(current.slot_of(SteamID(20)), Some(0));
        assert_eq!(current.slot_of(SteamID(30)), Some(1));
        assert_eq!(room_capacity(2, current.total_players()), 2);
        assert_eq!(room_capacity(4, current.total_players()), 4);
    }

    #[test]
    fn waiting_slots_require_a_consistent_member_list() {
        for members in [vec![20], vec![10], vec![10, 20, 0], vec![10, 20, 20]] {
            assert!(waiting_table(10, 20, members).is_none());
        }
        let table = waiting_table(30, 20, vec![20, 30, 10]).unwrap();
        assert_eq!(table.slot_of(SteamID(20)), Some(2));
    }

    #[test]
    fn missing_seats_do_not_disappear_on_handoff() {
        assert_eq!(room_capacity(4, 3), 4);
        assert_eq!(room_capacity(4, 2), 4);
        assert_eq!(room_capacity(0, 3), 3);
        assert_eq!(room_capacity(0, 1), 2);
        assert_eq!(room_capacity(u32::MAX, 2), crate::STEAM_MAX_PLAYERS as usize);
    }

    #[test]
    fn room_vote_local_cancel_clears_full_and_manual_sources_until_a_new_roster() {
        for (full, manual) in [(true, 0), (false, 1900)] {
            let cleared = client_countdown_sources(true, false, full, manual);
            assert_eq!(cleared, (false, 0));
            assert_eq!(client_countdown_sources(true, true, cleared.0, cleared.1), (false, 0));
            assert_eq!(client_countdown_sources(true, true, full, manual), (full, manual));
            assert_eq!(client_countdown_sources(false, false, full, manual), (full, manual));
        }
    }

    #[test]
    fn host_can_cancel_unified_countdown_even_while_client_input_is_locked() {
        for remaining in [2.0, 1.83, 0.0] {
            assert!(countdown_locked(true, remaining, 0));
            let cancelled = client_full_countdown(Some(remaining), false, true, 0.01);
            assert_eq!(cancelled, None);
            assert!(!countdown_locked(cancelled.is_some(), cancelled.unwrap_or_default(), 0));
            assert_eq!(client_full_countdown(cancelled, true, true, 0.0), Some(crate::STEAM_READY_COUNTDOWN_SECS));
        }
    }

    #[test]
    fn lock_still_applies_while_ready_or_manual_and_legacy_can_finish() {
        assert_eq!(client_full_countdown(Some(1.5), true, true, 1.0), Some(1.25));
        assert_eq!(client_full_countdown(Some(0.0), true, true, 0.1), Some(0.0));
        assert!(countdown_locked(false, 0.0, 1700));
        assert!(!countdown_locked(false, 0.0, 0));
        assert_eq!(client_full_countdown(Some(0.125), false, false, 0.25), Some(0.0));
        assert_eq!(client_full_countdown(Some(3.0), false, false, 0.1), None);
    }

    #[test]
    fn countdown_lock_prevents_editing_and_publishing_even_for_the_host() {
        assert!(!countdown_locked(false, 0.0, 0));
        assert!(!countdown_locked(true, 2.01, 0));
        assert!(!countdown_locked(false, 0.0, 2001));
        assert!(countdown_locked(false, 0.0, 2000));
        let locked = countdown_locked(true, 2.0, 0);
        assert!(locked);
        let before = editable_lobby(Some(7), true, false);
        let during = editable_lobby(Some(7), true, locked);
        assert_eq!(before, Some(7));
        assert_eq!(during, None);
        assert_eq!(editable_lobby(Some(7), false, false), None);
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        edits.open(before, &cfg, &room);
        edits.edit(before).unwrap().0.starting_gold += 1;
        assert!(!edits.save(during, &mut cfg, &mut room));
        assert_eq!(cfg, MatchConfig::default());
        edits.open(during, &cfg, &room);
        assert!(edits.edit(during).is_none());
        // Cancelling the countdown doesn't make a previously read-only panel editable.
        assert!(edits.edit(before).is_none());
        assert!(!edits.save(before, &mut cfg, &mut room));
    }

    #[test]
    fn missing_or_invalid_first_read_cannot_import_previous_room_or_suppress_late_rules() {
        let old = MatchConfig {
            total_rounds: 5,
            first_round_time_secs: 70.0,
            ..MatchConfig::default()
        };
        let fallback = MatchConfig {
            starting_gold: 35,
            ..MatchConfig::default()
        };
        for first in [None, Some("truncated".to_owned())] {
            let mut rules = RoomRules::default();
            let wire = old.to_meta_string();
            assert_eq!(rules.join(Some(wire.clone()), MatchConfig::default()), old);
            assert_eq!(rules.join(first, fallback.clone()), fallback);
            assert!(rules.update("still-invalid".into()).is_none());
            // Even if the new room published exactly the previous room's
            // settings, they must replace the temporary local fallback.
            assert_eq!(rules.update(wire.clone()), Some(old.clone()));
            assert!(rules.update(wire).is_none());
        }
    }

    #[test]
    fn changed_rules_between_join_and_first_poll_are_not_mistaken_for_a_baseline() {
        let mut rules = RoomRules::default();
        let first = MatchConfig::default();
        let new = MatchConfig {
            total_rounds: 1,
            ..first.clone()
        };
        assert_eq!(rules.join(Some(first.to_meta_string()), new.clone()), first);
        assert_eq!(rules.update(new.to_meta_string()), Some(new.clone()));
        assert!(rules.update(new.to_meta_string()).is_none());
    }

    #[test]
    fn viewer_closing_after_host_change_preserves_new_opening_gold_and_timer() {
        for save in [false, true] {
            let mut edits = RoomEdits::default();
            let mut cfg = MatchConfig::default();
            let mut room = RoomMeta::default();
            edits.open(None, &cfg, &room);
            let updated = MatchConfig {
                starting_gold: 77,
                first_round_time_secs: 15.0,
                ..cfg.clone()
            };
            cfg = RoomRules::default()
                .update(updated.to_meta_string())
                .unwrap();
            room.name = "new".into();
            assert!(edits.view(None).is_none());
            assert!(edits.edit(None).is_none());
            if save {
                assert!(!edits.save(None, &mut cfg, &mut room));
            } else {
                edits.discard();
            }
            assert_eq!(room.name, "new");
            let (_, mut state) =
                crate::initial_steam_state(3, 123, cfg.game_mode, cfg.base_regen, cfg);
            state.begin_first_round_config();
            assert_eq!(state.learn_remaining, 15.0);
            assert!(state.profiles.iter().all(|p| p.gold == 77));
        }
    }

    #[test]
    fn host_edits_are_invisible_to_ready_check_until_saved_once() {
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        let published = cfg.to_meta_string();
        for save in [false, true] {
            edits.open(Some(7), &cfg, &room);
            let (draft, meta) = edits.edit(Some(7)).unwrap();
            draft.starting_gold += 1;
            meta.note = "draft".into();
            assert_eq!(edits.view(Some(7)).unwrap().1.note, "draft");
            assert_eq!(cfg.to_meta_string(), published);
            assert_eq!(room.note, "");
            if save {
                assert!(edits.save(Some(7), &mut cfg, &mut room));
                assert_ne!(cfg.to_meta_string(), published);
                assert_eq!(room.note, "draft");
            } else {
                edits.discard();
                assert_eq!(cfg.to_meta_string(), published);
                assert_eq!(room.note, "");
            }
            assert!(!edits.save(Some(7), &mut cfg, &mut room));
        }
    }

    #[test]
    fn promotion_demotion_and_room_switch_do_not_authorize_stale_edits() {
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        edits.open(None, &cfg, &room);
        assert!(edits.edit(Some(7)).is_none());
        assert!(!edits.save(Some(7), &mut cfg, &mut room));
        for other in [None, Some(8)] {
            edits.open(Some(7), &cfg, &room);
            edits.edit(Some(7)).unwrap().1.name = "stale".into();
            assert!(edits.view(other).is_none());
            assert!(edits.edit(other).is_none());
            assert!(!edits.save(other, &mut cfg, &mut room));
            assert!(!edits.save(Some(7), &mut cfg, &mut room));
            assert!(room.name.is_empty());
        }
    }
}
