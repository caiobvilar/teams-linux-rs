//! Activity feed (`48:notifications`) parser, filtering, and presentation helpers.
//!
//! Static MSIX evidence (`26260.1717.5229.7049`, `30208`, `precompiled-shared-worker`,
//! and `precompiled-web-worker-inner~services_i`):
//! - Activity entries are messages in conversation `48:notifications`.
//! - Each item carries `properties.activity` (`activityType`, `activitySubtype`,
//!   `sourceUserId`, `sourceUserImDisplayName`, `sourceThreadId`, `sourceThreadTopic`,
//!   `sourceMessageId`, `sourceReplyChainId`, `messagePreview`) and `properties.isread`.
//! - Bell unseen count compares item timestamp against `properties.consumptionhorizon`
//!   (`"originalArrivalTimeMs;nowMs;activityId"`), which is updated when opening Activity.
//! - Mark all as read sets `properties.consumptionHorizonBookmark` (`"0;<nowMs>;0"`),
//!   and any activity with `version <= bookmarkMs` is considered read (`Zb` / `VGe`).
//! - Marking an individual item read writes `PUT .../48:notifications/messages/{id}/properties?name=isread`.

use serde_json::Value;

pub const FEED_CONVERSATION_ID: &str = "48:notifications";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    MentionEveryone,
    MentionPerson,
    MentionTag,
    Reaction(String),
    Reply,
    MissedCall,
    Other(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    pub unread_only: bool,
    pub mentions_only: bool,
    pub tag_mentions_only: bool,
    pub search_open: bool,
    pub search_query: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityHorizons {
    pub seen_horizon_ms: Option<i64>,
    pub read_bookmark_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityItem {
    pub id: String,
    pub timestamp: String,
    pub arrival_ms: i64,
    pub version_ms: i64,
    pub time_label: String,
    pub actor_id: Option<String>,
    pub actor_name: String,
    pub kind: ActivityKind,
    pub preview: String,
    pub source_thread_id: Option<String>,
    pub source_thread_topic: Option<String>,
    pub source_message_id: Option<String>,
    pub source_reply_chain_id: Option<String>,
    pub is_read: bool,
}

impl ActivityItem {
    pub fn is_mention(&self) -> bool {
        matches!(
            self.kind,
            ActivityKind::MentionEveryone | ActivityKind::MentionPerson | ActivityKind::MentionTag
        )
    }

    pub fn is_tag_mention(&self) -> bool {
        matches!(self.kind, ActivityKind::MentionTag)
    }

    pub fn is_direct_chat(&self) -> bool {
        self.source_thread_id
            .as_deref()
            .is_some_and(|id| id.contains("@unq.gbl.spaces"))
    }
}

pub fn unread_count(items: &[ActivityItem]) -> usize {
    items.iter().filter(|item| !item.is_read).count()
}

/// Number of unseen unread activities shown on the left-rail Activity bell badge.
/// Matches official Teams `BellCountProcessor::getUnreadMetadataInfo`:
/// items newer than `consumptionhorizon` that are not read.
pub fn bell_count(items: &[ActivityItem], seen_horizon_ms: Option<i64>) -> usize {
    items
        .iter()
        .filter(|item| !item.is_read && seen_horizon_ms.map_or(true, |horizon| item.arrival_ms > horizon))
        .count()
}

pub fn apply_read_bookmark(items: &mut [ActivityItem], bookmark_ms: i64) {
    for item in items {
        if item.version_ms <= bookmark_ms {
            item.is_read = true;
        }
    }
}

pub fn matches_filter(item: &ActivityItem, filter: &ActivityFilter) -> bool {
    if filter.unread_only && item.is_read {
        return false;
    }
    if filter.mentions_only && !item.is_mention() {
        return false;
    }
    if filter.tag_mentions_only && !item.is_tag_mention() {
        return false;
    }
    let q = filter.search_query.trim().to_lowercase();
    if !q.is_empty() {
        let hay = format!(
            "{} {} {}",
            item.actor_name.to_lowercase(),
            item.preview.to_lowercase(),
            item.source_thread_topic
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
        );
        if !hay.contains(&q) {
            return false;
        }
    }
    true
}

pub fn headline(item: &ActivityItem) -> String {
    let actor = if item.actor_name.trim().is_empty() {
        crate::i18n::tr("Someone")
    } else {
        item.actor_name.as_str()
    };
    match &item.kind {
        ActivityKind::MentionEveryone => {
            crate::i18n::format("{actor} mentioned everyone", &[("actor", &actor)])
        }
        ActivityKind::MentionPerson => {
            crate::i18n::format("{actor} mentioned you", &[("actor", &actor)])
        }
        ActivityKind::MentionTag => {
            crate::i18n::format("{actor} mentioned a tag", &[("actor", &actor)])
        }
        ActivityKind::Reaction(_) => {
            crate::i18n::format("{actor} reacted to your message", &[("actor", &actor)])
        }
        ActivityKind::Reply => {
            crate::i18n::format("{actor} replied to your message", &[("actor", &actor)])
        }
        ActivityKind::MissedCall => {
            crate::i18n::format("Missed call from {actor}", &[("actor", &actor)])
        }
        ActivityKind::Other(title) if !title.trim().is_empty() => title.clone(),
        ActivityKind::Other(_) => actor.to_owned(),
    }
}

pub fn context_label(item: &ActivityItem, known_chat_title: Option<&str>) -> String {
    if item.is_direct_chat() {
        return crate::i18n::tr("In chat with you").to_owned();
    }
    if let Some(topic) = item
        .source_thread_topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return topic.to_owned();
    }
    if let Some(title) = known_chat_title.map(str::trim).filter(|s| !s.is_empty()) {
        return title.to_owned();
    }
    String::new()
}

/// Resolve a `48:notifications` reaction subtype into a bundled `assets/reactions/` catalog token.
pub fn reaction_catalog_token(subtype: &str) -> String {
    let key = subtype.trim();
    if let Some(canonical) = crate::reactions::key(key) {
        if crate::reaction_catalog::resolve_key(canonical).is_some() {
            return canonical.to_owned();
        }
    }
    let lower = key.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "like" | "yes" | "thumbsup" => "like",
        "heart" | "love" => "heart",
        "laugh" | "haha" => "laugh",
        "surprised" | "wow" => "surprised",
        "sad" | "cry" => "sad",
        "angry" => "angry",
        "applause" | "clap" => "clappinghands",
        other => other,
    };
    if crate::reaction_catalog::resolve_key(mapped).is_some() {
        mapped.to_owned()
    } else {
        "like".to_owned()
    }
}

/// Parse the numeric horizon timestamp (ms) from a `consumptionhorizon` string `"arrivalMs;sentMs;msgId"`.
pub fn parse_horizon_ms(raw: Option<&str>) -> Option<i64> {
    let raw = raw?.trim();
    raw.split(';').next()?.trim().parse::<i64>().ok()
}

/// Parse the Mark-All-As-Read bookmark timestamp (ms) from `consumptionHorizonBookmark`.
/// Official Teams (`VGe`) writes `"0;<timestampMs>;0"` and uses part `[1]` when part `[0] == 0`.
pub fn parse_bookmark_ms(raw: Option<&str>) -> Option<i64> {
    let raw = raw?.trim();
    let mut parts = raw.split(';');
    let first = parts.next()?.trim().parse::<i64>().ok()?;
    if first == 0 {
        parts.next()?.trim().parse::<i64>().ok().filter(|v| *v > 0)
    } else if first > 0 {
        Some(first)
    } else {
        None
    }
}

pub fn parse_activity_page(
    body: &Value,
    horizons: ActivityHorizons,
    owner_id: &str,
) -> (Vec<ActivityItem>, Option<String>) {
    let backward = body
        .pointer("/_metadata/backwardLink")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .map(str::to_owned);
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return (Vec::new(), backward);
    };
    let owner_guid = crate::avatars::person_id(owner_id);
    let today = chrono::Local::now().date_naive();
    let mut items = Vec::with_capacity(messages.len());
    for message in messages.iter().take(100) {
        if let Some(item) = parse_activity_message(message, horizons, owner_guid.as_deref(), today) {
            items.push(item);
        }
    }
    (items, backward)
}

fn parse_activity_message(
    message: &Value,
    horizons: ActivityHorizons,
    owner_guid: Option<&str>,
    today: chrono::NaiveDate,
) -> Option<ActivityItem> {
    let id = message.get("id").and_then(Value::as_str)?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let props = message.get("properties");
    if props
        .and_then(|p| p.get("deletetime"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return None;
    }
    let activity_val: Option<Value> = props.and_then(|p| p.get("activity")).and_then(|raw| match raw {
        Value::Object(_) => Some(raw.clone()),
        Value::String(s) if s.len() <= 64 * 1024 => serde_json::from_str(s).ok(),
        _ => None,
    });
    let activity = activity_val.as_ref()?;

    let activity_type = activity
        .get("activityType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let activity_subtype = activity
        .get("activitySubtype")
        .or_else(|| activity.get("activitySubType"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();

    let source_user_id = activity
        .get("sourceUserId")
        .and_then(Value::as_str)
        .or_else(|| message.get("from").and_then(Value::as_str));
    let actor_id = source_user_id.and_then(crate::avatars::person_id);
    if owner_guid.is_some() && actor_id.as_deref() == owner_guid {
        // Ignore self-authored echoes in the feed.
        return None;
    }

    let actor_name = activity
        .get("sourceUserImDisplayName")
        .and_then(Value::as_str)
        .and_then(crate::sender_names::known)
        .or_else(|| {
            message
                .get("imdisplayname")
                .and_then(Value::as_str)
                .and_then(crate::sender_names::known)
        })
        .unwrap_or_default()
        .to_owned();

    let title_fallback = activity
        .get("titleText")
        .or_else(|| activity.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();

    let kind = classify_activity(activity_type, activity_subtype, title_fallback);

    let raw_preview = activity
        .get("messagePreview")
        .and_then(Value::as_str)
        .or_else(|| message.get("content").and_then(Value::as_str))
        .unwrap_or_default();
    let preview = strip_html_preview(raw_preview);

    let source_thread_id = activity
        .get("sourceThreadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .map(str::to_owned);
    let source_thread_topic = activity
        .get("sourceThreadTopic")
        .or_else(|| activity.get("sourceThreadName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .map(str::to_owned);
    let source_message_id = activity
        .get("sourceMessageId")
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string())))
        .filter(|s| !s.trim().is_empty());
    let source_reply_chain_id = activity
        .get("sourceReplyChainId")
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string())))
        .filter(|s| !s.trim().is_empty());

    let raw_time = message
        .get("originalarrivaltime")
        .or_else(|| message.get("composetime"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let parsed_dt = chrono::DateTime::parse_from_rfc3339(raw_time).ok();
    let timestamp = parsed_dt
        .map(|dt| dt.with_timezone(&chrono::Utc).to_rfc3339())
        .unwrap_or_else(|| raw_time.to_owned());
    let time_label = parsed_dt
        .map(|dt| {
            let local = dt.with_timezone(&chrono::Local);
            if local.date_naive() == today {
                local.format("%H:%M").to_string()
            } else {
                local.format("%d/%m").to_string()
            }
        })
        .unwrap_or_default();

    let explicit_read = props
        .and_then(|p| p.get("isread"))
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        });
    let arrival_ms = parsed_dt
        .map(|dt| dt.timestamp_millis())
        .or_else(|| id.parse::<i64>().ok())
        .unwrap_or(0);
    let version_ms = message
        .get("version")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
        .unwrap_or(arrival_ms);
    let is_read = if horizons.read_bookmark_ms.is_some_and(|bm| bm >= version_ms) {
        true
    } else {
        explicit_read.unwrap_or(false)
    };

    Some(ActivityItem {
        id,
        timestamp,
        arrival_ms,
        version_ms,
        time_label,
        actor_id,
        actor_name,
        kind,
        preview,
        source_thread_id,
        source_thread_topic,
        source_message_id,
        source_reply_chain_id,
        is_read,
    })
}

fn classify_activity(activity_type: &str, subtype: &str, title_fallback: String) -> ActivityKind {
    let t = activity_type.to_ascii_lowercase();
    let s = subtype.to_ascii_lowercase();
    match t.as_str() {
        "mention" | "mentioninchat" | "mentionincommunity" | "mentioninsubcommunity" => {
            match s.as_str() {
                "everyone" | "team" | "channel" => ActivityKind::MentionEveryone,
                "tag" => ActivityKind::MentionTag,
                _ => ActivityKind::MentionPerson,
            }
        }
        "reaction" | "reactioninchat" | "reactionincommunity" | "reactioninsubcommunity" => {
            ActivityKind::Reaction(if subtype.is_empty() {
                "like".into()
            } else {
                subtype.to_owned()
            })
        }
        "like" | "likeinchat" => ActivityKind::Reaction("like".into()),
        "reply" | "replytoreply" | "communityreply" | "communityreplytoreply" => {
            ActivityKind::Reply
        }
        "missedcall" | "call" if s.is_empty() || s.contains("missed") => ActivityKind::MissedCall,
        _ => ActivityKind::Other(title_fallback),
    }
}

fn strip_html_preview(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(256));
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_activity_mentions_reactions_and_read_state() {
        let body = json!({
            "messages": [
                {
                    "id": "1765370000000",
                    "originalarrivaltime": "2026-12-10T13:13:00Z",
                    "properties": {
                        "isread": "false",
                        "activity": {
                            "activityType": "mentionInChat",
                            "activitySubtype": "everyone",
                            "sourceUserId": "8:orgid:11111111-1111-4111-8111-111111111111",
                            "sourceUserImDisplayName": "Ana Paula",
                            "sourceThreadId": "19:group@thread.v2",
                            "sourceThreadTopic": "Product Squad",
                            "sourceMessageId": "1765369999000",
                            "messagePreview": "<p>Good morning everyone, release review is ready</p>"
                        }
                    }
                },
                {
                    "id": "1765360000000",
                    "originalarrivaltime": "2026-12-10T12:56:00Z",
                    "properties": {
                        "activity": "{\"activityType\":\"reactionInChat\",\"activitySubtype\":\"heart\",\"sourceUserId\":\"8:orgid:22222222-2222-4222-8222-222222222222\",\"sourceUserImDisplayName\":\"Bruno Costa\",\"sourceThreadId\":\"19:me_peer@unq.gbl.spaces\",\"sourceMessageId\":\"1765359999000\",\"messagePreview\":\"blur filter running on NPU\"}"
                    }
                }
            ],
            "_metadata": {
                "backwardLink": "https://amer.ng.msg.teams.microsoft.com/v1/users/ME/conversations/48:notifications/messages?startTime=1"
            }
        });
        let horizons = ActivityHorizons {
            seen_horizon_ms: parse_horizon_ms(Some("1796907600000;1796907600000;1796907360000")),
            read_bookmark_ms: parse_bookmark_ms(Some("0;1796907600000;0")),
        };
        assert_eq!(horizons.seen_horizon_ms, Some(1796907600000));
        assert_eq!(horizons.read_bookmark_ms, Some(1796907600000));
        let (items, back) = parse_activity_page(&body, horizons, "99999999-9999-4999-8999-999999999999");
        assert!(back.is_some());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, ActivityKind::MentionEveryone);
        assert!(!items[0].is_read);
        assert_eq!(items[0].preview, "Good morning everyone, release review is ready");
        assert_eq!(context_label(&items[0], None), "Product Squad");
        assert_eq!(items[1].kind, ActivityKind::Reaction("heart".into()));
        assert!(items[1].is_read); // arrival_ms <= read_bookmark_ms
        assert!(items[1].is_direct_chat());
        assert_eq!(reaction_catalog_token("heart"), "heart");
        assert_eq!(reaction_catalog_token("laugh"), "laugh");
        assert_eq!(unread_count(&items), 1);
        assert_eq!(bell_count(&items, horizons.seen_horizon_ms), 1);
        // Opening Activity advances seen_horizon_ms to the newest item -> bell count drops to 0.
        assert_eq!(bell_count(&items, Some(items[0].arrival_ms)), 0);

        // Even when a message has explicit properties.isread = "false", consumptionHorizonBookmark >= version marks it read.
        let bookmark_all = ActivityHorizons {
            seen_horizon_ms: Some(items[0].arrival_ms),
            read_bookmark_ms: Some(items[0].version_ms),
        };
        let (all_read, _) = parse_activity_page(&body, bookmark_all, "99999999-9999-4999-8999-999999999999");
        assert_eq!(unread_count(&all_read), 0);

        let unread_filter = ActivityFilter { unread_only: true, ..Default::default() };
        assert!(matches_filter(&items[0], &unread_filter));
        assert!(!matches_filter(&items[1], &unread_filter));
    }
}
