//! Live meeting reactions and raise-hand wire helpers.
//!
//! Contracts observed statically in Teams Windows `26260.1717.5229.7049`:
//! - Official button order (`unified-bar-container-manager` `Fw`):
//!   `like`, `heart`, `applause`, `laugh`, `surprised`.
//! - Incoming NGC reactions arrive on `/conversation/receiveMessage/`
//!   (`calling-pluginless::handleReceiveMessage`, `114419::MeetingReactionsService`).
//! - Raise hand uses `links.publishState` (`stateType: "raiseHands"`, `level: "user"`)
//!   and `links.removeState` (`scope: "specified"` or `"all"`).

use serde_json::Value;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const REACTION_TTL: Duration = Duration::from_secs(5);
const MAX_ACTIVE_REACTIONS: usize = 24;
const MAX_INCOMING_MESSAGES: usize = 32;
const MAX_VALUES_PER_MESSAGE: usize = 16;
const MAX_DEDUP_IDS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MeetingReactionKind {
    Like,
    Heart,
    Applause,
    Laugh,
    Surprised,
}

impl MeetingReactionKind {
    /// Exact Teams meeting reaction bar order (`Fw` in `unified-bar-container-manager`).
    pub const ALL: [Self; 5] = [
        Self::Like,
        Self::Heart,
        Self::Applause,
        Self::Laugh,
        Self::Surprised,
    ];

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Heart => "heart",
            Self::Applause => "applause",
            Self::Laugh => "laugh",
            Self::Surprised => "surprised",
        }
    }

    pub fn from_wire(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "like" => Some(Self::Like),
            "heart" => Some(Self::Heart),
            "applause" => Some(Self::Applause),
            "laugh" => Some(Self::Laugh),
            "surprised" => Some(Self::Surprised),
            _ => None,
        }
    }

    pub const fn is_diverse(self) -> bool {
        matches!(self, Self::Like | Self::Applause)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Like => crate::i18n::tr("Like"),
            Self::Heart => crate::i18n::tr("Heart"),
            Self::Applause => crate::i18n::tr("Applause"),
            Self::Laugh => crate::i18n::tr("Laugh"),
            Self::Surprised => crate::i18n::tr("Surprised"),
        }
    }

    /// Maps a meeting reaction wire type to the bundled `assets/reactions/` catalog token.
    pub fn catalog_token(self, skin_tone: Option<u8>) -> String {
        let base = match self {
            Self::Like => "like",
            Self::Heart => "heart",
            Self::Applause => "clappinghands",
            Self::Laugh => "laugh",
            Self::Surprised => "surprised",
        };
        if self.is_diverse() {
            if let Some(tone) = skin_tone.filter(|t| (1..=5).contains(t)) {
                return format!("{base}-tone{tone}");
            }
        }
        base.to_owned()
    }
}

/// Maps an optional Teams skin tone (`0..=5`) to the bundled raised-hand PNG token.
pub fn raise_hand_token(skin_tone: Option<u8>) -> String {
    if let Some(tone) = skin_tone.filter(|t| (1..=5).contains(t)) {
        format!("270b_raisedhand-tone{tone}")
    } else {
        "270b_raisedhand".to_owned()
    }
}

/// Convert the user's configured skin tone preference into the Teams wire `skinTone` index (`0..=5`).
pub fn wire_skin_tone(tone: crate::preferences::SkinTone) -> Option<u8> {
    let idx = crate::reaction_catalog::tone_index(tone) as u8;
    (idx > 0).then_some(idx)
}

#[derive(Clone, PartialEq, Eq)]
pub struct IncomingReaction {
    pub reaction_id: Option<String>,
    /// Opaque sender MRI from `from.id`. Never log or render directly.
    pub participant_id: String,
    pub endpoint_participant_id: Option<String>,
    pub kind: MeetingReactionKind,
    pub skin_tone: Option<u8>,
    pub count: u32,
}

impl std::fmt::Debug for IncomingReaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncomingReaction")
            .field("kind", &self.kind)
            .field("skin_tone", &self.skin_tone)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LiveReaction {
    pub seq: u64,
    /// Opaque participant MRI for matching tiles. Omitted from Debug.
    pub participant_id: String,
    pub sender_label: String,
    pub kind: MeetingReactionKind,
    pub skin_tone: Option<u8>,
    pub count: u32,
    pub expires_at: Instant,
}

impl std::fmt::Debug for LiveReaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveReaction")
            .field("seq", &self.seq)
            .field("kind", &self.kind)
            .field("skin_tone", &self.skin_tone)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct ReactionFeed {
    next_seq: u64,
    items: VecDeque<LiveReaction>,
    seen_ids: VecDeque<String>,
}

impl ReactionFeed {
    pub fn record_local_sent(
        &mut self,
        reaction_id: &str,
        participant_id: String,
        sender_label: String,
        kind: MeetingReactionKind,
        skin_tone: Option<u8>,
        now: Instant,
    ) {
        self.remember_id(reaction_id);
        self.push_entry(participant_id, sender_label, kind, skin_tone, 1, now);
    }

    pub fn push_incoming(
        &mut self,
        incoming: IncomingReaction,
        sender_label: String,
        now: Instant,
    ) -> bool {
        if let Some(id) = incoming.reaction_id.as_deref() {
            if self.seen_ids.iter().any(|seen| seen == id) {
                return false;
            }
            self.remember_id(id);
        }
        self.push_entry(
            incoming.participant_id,
            sender_label,
            incoming.kind,
            incoming.skin_tone,
            incoming.count,
            now,
        );
        true
    }

    fn remember_id(&mut self, id: &str) {
        if id.is_empty() || id.len() > 128 {
            return;
        }
        if self.seen_ids.len() >= MAX_DEDUP_IDS {
            self.seen_ids.pop_front();
        }
        self.seen_ids.push_back(id.to_owned());
    }

    fn push_entry(
        &mut self,
        participant_id: String,
        sender_label: String,
        kind: MeetingReactionKind,
        skin_tone: Option<u8>,
        count: u32,
        now: Instant,
    ) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let entry = LiveReaction {
            seq: self.next_seq,
            participant_id,
            sender_label,
            kind,
            skin_tone: skin_tone.filter(|t| *t <= 5),
            count: count.max(1),
            expires_at: now + REACTION_TTL,
        };
        if self.items.len() >= MAX_ACTIVE_REACTIONS {
            self.items.pop_front();
        }
        self.items.push_back(entry);
    }

    pub fn prune(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.expires_at > now);
        self.items.len() != before
    }

    pub fn snapshot(&self) -> Vec<LiveReaction> {
        self.items.iter().cloned().collect()
    }
}

/// Parse `/conversation/receiveMessage/` payloads matching `calling-pluginless::handleReceiveMessage`.
pub fn parse_incoming_reactions(body: &Value) -> Vec<IncomingReaction> {
    let items: Vec<&Value> = match body.get("messageContent") {
        Some(Value::Array(list)) => list.iter().take(MAX_INCOMING_MESSAGES).collect(),
        _ => vec![body],
    };
    let top_from = body.get("from");
    let mut out = Vec::new();
    for item in items {
        let Some(kind_str) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        if !kind_str.eq_ignore_ascii_case("Reaction") {
            continue;
        }
        let from = item.get("from").or(top_from);
        let participant_id = from
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            .unwrap_or_default()
            .to_owned();
        let endpoint_participant_id = from
            .and_then(|f| f.get("participantId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned);
        let Some(values) = item
            .get("payload")
            .and_then(|p| p.get("values"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for entry in values.iter().take(MAX_VALUES_PER_MESSAGE) {
            let Some(name) = entry.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(kind) = MeetingReactionKind::from_wire(name) else {
                continue;
            };
            let count = entry
                .get("count")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(1)
                .max(1);
            let skin_tone = entry
                .get("attributes")
                .and_then(|a| a.get("skinTone"))
                .and_then(parse_skin_tone_value);
            let reaction_id = entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                .map(str::to_owned);
            out.push(IncomingReaction {
                reaction_id,
                participant_id: participant_id.clone(),
                endpoint_participant_id: endpoint_participant_id.clone(),
                kind,
                skin_tone,
                count,
            });
        }
    }
    out
}

/// Extract `stateId` from a `publishState` HTTP response (`calling-pluginless::parsePublishStateResult`).
pub fn parse_publish_state_id(body: &Value) -> Option<String> {
    let response = body.get("publishStateResponse")?;
    let candidate = response
        .get("stateId")
        .and_then(Value::as_str)
        .or_else(|| {
            response
                .get("results")
                .and_then(Value::as_array)
                .and_then(|results| results.first())
                .and_then(|first| first.get("stateId"))
                .and_then(Value::as_str)
        })?;
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn parse_skin_tone_value(value: &Value) -> Option<u8> {
    if let Some(n) = value.as_u64() {
        return u8::try_from(n).ok().filter(|tone| *tone <= 5);
    }
    if let Some(s) = value.as_str() {
        if let Ok(n) = s.trim().parse::<u8>() {
            return (n <= 5).then_some(n);
        }
        return match s.trim().to_ascii_lowercase().as_str() {
            "default" | "none" => Some(0),
            "light" | "tone1" => Some(1),
            "mediumlight" | "medium-light" | "tone2" => Some(2),
            "medium" | "tone3" => Some(3),
            "mediumdark" | "medium-dark" | "tone4" => Some(4),
            "dark" | "tone5" => Some(5),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn official_reaction_order_and_bundled_catalog_tokens_are_valid() {
        let names: Vec<_> = MeetingReactionKind::ALL
            .iter()
            .map(|kind| kind.wire_name())
            .collect();
        assert_eq!(names, ["like", "heart", "applause", "laugh", "surprised"]);
        for kind in MeetingReactionKind::ALL {
            assert_eq!(MeetingReactionKind::from_wire(kind.wire_name()), Some(kind));
            let default_token = kind.catalog_token(None);
            assert!(
                crate::reaction_catalog::resolve_key(&default_token).is_some(),
                "bundled art missing for {default_token}"
            );
            let toned_token = kind.catalog_token(Some(3));
            assert!(
                crate::reaction_catalog::resolve_key(&toned_token).is_some(),
                "bundled art missing for {toned_token}"
            );
        }
        assert_eq!(MeetingReactionKind::Heart.catalog_token(Some(3)), "heart");
        assert_eq!(MeetingReactionKind::Like.catalog_token(Some(2)), "like-tone2");
        assert_eq!(
            MeetingReactionKind::Applause.catalog_token(Some(4)),
            "clappinghands-tone4"
        );
        assert!(crate::reaction_catalog::resolve_key(&raise_hand_token(None)).is_some());
        assert!(crate::reaction_catalog::resolve_key(&raise_hand_token(Some(3))).is_some());
    }

    #[test]
    fn parses_ngc_receive_message_reaction_batch_and_single_envelope() {
        let batch = json!({
            "messageContent": [
                {
                    "operationId": "op-1",
                    "type": "Reaction",
                    "from": {
                        "id": "8:orgid:alice",
                        "participantId": "leg-alice",
                        "endpointId": "ep-alice"
                    },
                    "payload": {
                        "values": [
                            {"id": "rx-1", "name": "applause", "count": 2, "attributes": {"skinTone": 3}},
                            {"id": "rx-2", "name": "unknownType", "count": 1}
                        ]
                    }
                },
                {
                    "operationId": "op-2",
                    "type": "FacilitatorNotification",
                    "from": {"id": "8:orgid:bot"},
                    "payload": {"values": [{"name": "like", "count": 1}]}
                }
            ]
        });
        let parsed = parse_incoming_reactions(&batch);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].participant_id, "8:orgid:alice");
        assert_eq!(parsed[0].endpoint_participant_id.as_deref(), Some("leg-alice"));
        assert_eq!(parsed[0].kind, MeetingReactionKind::Applause);
        assert_eq!(parsed[0].skin_tone, Some(3));
        assert_eq!(parsed[0].count, 2);
        assert_eq!(parsed[0].reaction_id.as_deref(), Some("rx-1"));

        let single = json!({
            "operationId": "op-3",
            "type": "Reaction",
            "from": {"id": "8:orgid:bob"},
            "payload": {"values": [{"name": "heart", "count": 1}]}
        });
        let parsed_single = parse_incoming_reactions(&single);
        assert_eq!(parsed_single.len(), 1);
        assert_eq!(parsed_single[0].kind, MeetingReactionKind::Heart);
        assert_eq!(parsed_single[0].skin_tone, None);
    }

    #[test]
    fn reaction_feed_deduplicates_self_echo_and_expires_after_ttl() {
        let mut feed = ReactionFeed::default();
        let t0 = Instant::now();
        feed.record_local_sent(
            "rx-self-1",
            "8:orgid:self".into(),
            "You".into(),
            MeetingReactionKind::Like,
            Some(2),
            t0,
        );
        assert_eq!(feed.snapshot().len(), 1);
        let duplicate = IncomingReaction {
            reaction_id: Some("rx-self-1".into()),
            participant_id: "8:orgid:self".into(),
            endpoint_participant_id: None,
            kind: MeetingReactionKind::Like,
            skin_tone: Some(2),
            count: 1,
        };
        assert!(!feed.push_incoming(duplicate, "You".into(), t0 + Duration::from_millis(200)));
        assert_eq!(feed.snapshot().len(), 1);
        assert!(!feed.prune(t0 + Duration::from_secs(4)));
        assert!(feed.prune(t0 + REACTION_TTL + Duration::from_millis(1)));
        assert!(feed.snapshot().is_empty());
    }

    #[test]
    fn parses_publish_state_id_from_direct_and_results_shapes() {
        assert_eq!(
            parse_publish_state_id(&json!({"publishStateResponse": {"stateId": "state-abc"}})).as_deref(),
            Some("state-abc")
        );
        assert_eq!(
            parse_publish_state_id(&json!({
                "publishStateResponse": {"results": [{"stateId": "state-xyz"}]}
            }))
            .as_deref(),
            Some("state-xyz")
        );
        assert!(parse_publish_state_id(&json!({"publishStateResponse": {"stateId": "bad\nstate"}})).is_none());
        assert!(parse_publish_state_id(&json!({})).is_none());
    }
}
