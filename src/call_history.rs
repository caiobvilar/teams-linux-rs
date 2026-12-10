//! Call history (`48:calllogs`) parser, filtering, and presentation helpers.
//!
//! Static MSIX evidence (`26260.1717.5229.7049`, `precompiled-shared-worker` `CallLogDbRow`
//! and `389928` `reduceCallHistoryMessages`):
//! - Personal call history entries are messages in conversation `48:calllogs`.
//! - Each message carries `properties["call-log"]` (JSON string or object) with:
//!   `callId`, `callDirection` (`incoming`|`outgoing`), `callState` (`missed`|`accepted`|
//!   `declined`|`acceptedElsewhere`), `callType` (`twoParty`|`multiParty`), `sessionType`,
//!   `isDeleted`, `startTime`, `connectTime`, `endTime`, `originatorParticipant`,
//!   `targetParticipant`, `participantList`, and `threadId`.
//! - `ScreenSharing` sessions, deleted `callId`s, `callParkService`, and empty outgoing
//!   entries are filtered out.

use chrono::{Datelike, Duration, Local, NaiveDate, Weekday};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const FEED_CONVERSATION_ID: &str = "48:calllogs";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    Accepted,
    Missed,
    Declined,
    AcceptedElsewhere,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallHistoryFilter {
    #[default]
    All,
    Missed,
    Incoming,
    Outgoing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallParticipant {
    pub raw_id: String,
    pub person_id: Option<String>,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallHistoryItem {
    pub id: String,
    pub call_id: String,
    pub direction: CallDirection,
    pub state: CallState,
    pub is_group: bool,
    pub originator: Option<CallParticipant>,
    pub target: Option<CallParticipant>,
    pub participants: Vec<CallParticipant>,
    pub peer_id: Option<String>,
    pub peer_name: String,
    pub thread_id: Option<String>,
    pub start_ms: i64,
    pub duration_secs: Option<u64>,
    pub date_label: String,
    pub duration_label: String,
}

impl CallHistoryItem {
    pub fn is_missed(&self) -> bool {
        self.direction == CallDirection::Incoming && self.state == CallState::Missed
    }

    pub fn is_outgoing(&self) -> bool {
        self.direction == CallDirection::Outgoing
    }

    pub fn matches_filter(&self, filter: CallHistoryFilter) -> bool {
        match filter {
            CallHistoryFilter::All => true,
            CallHistoryFilter::Missed => self.is_missed(),
            CallHistoryFilter::Incoming => self.direction == CallDirection::Incoming,
            CallHistoryFilter::Outgoing => self.direction == CallDirection::Outgoing,
        }
    }

    pub fn title(&self, known_chat_title: Option<&str>) -> String {
        if self.is_group {
            if let Some(title) = known_chat_title.map(str::trim).filter(|s| !s.is_empty()) {
                return title.to_owned();
            }
            if !self.peer_name.trim().is_empty() {
                return self.peer_name.clone();
            }
            return crate::i18n::tr("Group call").to_owned();
        }
        if !self.peer_name.trim().is_empty() {
            return self.peer_name.clone();
        }
        if let Some(title) = known_chat_title.map(str::trim).filter(|s| !s.is_empty()) {
            return title.to_owned();
        }
        crate::i18n::tr("Unknown caller").to_owned()
    }

    pub fn subtitle(&self) -> String {
        if self.is_missed() {
            return crate::i18n::tr("Missed call").to_owned();
        }
        if self.state == CallState::Declined {
            return crate::i18n::tr("Declined").to_owned();
        }
        if self.is_group && self.direction == CallDirection::Incoming {
            if let Some(name) = self
                .originator
                .as_ref()
                .map(|p| p.display_name.trim())
                .filter(|s| !s.is_empty())
            {
                return crate::i18n::format("Incoming from {name}", &[("name", &name)]);
            }
        }
        match self.direction {
            CallDirection::Incoming => crate::i18n::tr("Incoming").to_owned(),
            CallDirection::Outgoing => crate::i18n::tr("Outgoing").to_owned(),
            CallDirection::Unknown => crate::i18n::tr("Call").to_owned(),
        }
    }
}

pub fn format_duration(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_secs = secs % 60;
    if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}min")
        } else {
            format!("{hours}h")
        }
    } else if mins > 0 {
        if rem_secs > 0 {
            format!("{mins}min {rem_secs}s")
        } else {
            format!("{mins}min")
        }
    } else {
        format!("{rem_secs}s")
    }
}

fn format_date_label(local: chrono::DateTime<Local>, today: NaiveDate) -> String {
    let date = local.date_naive();
    if date == today {
        return local.format("%H:%M").to_string();
    }
    if date == today - Duration::days(1) {
        return crate::i18n::tr("Yesterday").to_owned();
    }
    let delta = (today - date).num_days();
    if (2..=6).contains(&delta) {
        let day = match local.weekday() {
            Weekday::Mon => crate::i18n::tr("Monday"),
            Weekday::Tue => crate::i18n::tr("Tuesday"),
            Weekday::Wed => crate::i18n::tr("Wednesday"),
            Weekday::Thu => crate::i18n::tr("Thursday"),
            Weekday::Fri => crate::i18n::tr("Friday"),
            Weekday::Sat => crate::i18n::tr("Saturday"),
            Weekday::Sun => crate::i18n::tr("Sunday"),
        };
        return day.to_owned();
    }
    local.format("%d/%m/%Y").to_string()
}

fn parse_participant(val: &Value) -> Option<CallParticipant> {
    let obj = val.as_object()?;
    let raw_id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let display_name = obj
        .get("displayName")
        .and_then(Value::as_str)
        .and_then(crate::sender_names::known)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if let Some(phone) = raw_id.strip_prefix("4:") {
                phone.to_owned()
            } else {
                String::new()
            }
        });
    if raw_id.is_empty() && display_name.is_empty() {
        return None;
    }
    let person_id = crate::avatars::person_id(&raw_id);
    Some(CallParticipant {
        raw_id,
        person_id,
        display_name,
    })
}

fn is_bot_mri(raw_id: &str) -> bool {
    raw_id.starts_with("28:") || raw_id.starts_with("8:28:")
}

pub fn parse_call_history_page(
    body: &Value,
    owner_id: &str,
) -> (Vec<CallHistoryItem>, Option<String>) {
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
    let today = Local::now().date_naive();

    let mut deleted_call_ids: HashSet<String> = HashSet::new();
    let mut parsed_raw: Vec<(Value, &Value)> = Vec::with_capacity(messages.len());
    for message in messages.iter().take(150) {
        let Some(props) = message.get("properties") else {
            continue;
        };
        let Some(raw_log) = props.get("call-log") else {
            continue;
        };
        let log_val: Option<Value> = match raw_log {
            Value::Object(_) => Some(raw_log.clone()),
            Value::String(s) if s.len() <= 128 * 1024 => serde_json::from_str(s).ok(),
            _ => None,
        };
        let Some(log) = log_val else {
            continue;
        };
        let call_id = log
            .get("callId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if log.get("isDeleted").and_then(Value::as_bool) == Some(true)
            || props
                .get("deletetime")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            if !call_id.is_empty() {
                deleted_call_ids.insert(call_id.to_owned());
            }
            continue;
        }
        parsed_raw.push((log, message));
    }

    let mut items: Vec<CallHistoryItem> = Vec::new();
    let mut index_by_call_id: HashMap<String, usize> = HashMap::new();

    for (log, message) in parsed_raw {
        let Some(item) = parse_call_log_entry(
            &log,
            message,
            owner_guid.as_deref(),
            &deleted_call_ids,
            today,
        ) else {
            continue;
        };
        if !item.call_id.is_empty() {
            if let Some(&existing_idx) = index_by_call_id.get(&item.call_id) {
                let existing = &mut items[existing_idx];
                let existing_dur = existing.duration_secs.unwrap_or(0);
                let new_dur = item.duration_secs.unwrap_or(0);
                if new_dur > existing_dur || item.start_ms > existing.start_ms {
                    *existing = item;
                }
                continue;
            }
            index_by_call_id.insert(item.call_id.clone(), items.len());
        }
        items.push(item);
    }

    items.sort_by(|a, b| b.start_ms.cmp(&a.start_ms));
    (items, backward)
}

fn parse_call_log_entry(
    log: &Value,
    message: &Value,
    owner_guid: Option<&str>,
    deleted_call_ids: &HashSet<String>,
    today: NaiveDate,
) -> Option<CallHistoryItem> {
    let id = message
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let call_id = log
        .get("callId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if !call_id.is_empty() && deleted_call_ids.contains(&call_id) {
        return None;
    }

    let session_type = log
        .get("sessionType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if session_type.eq_ignore_ascii_case("screensharing") {
        return None;
    }

    if log
        .pointer("/targetParticipant/type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("callParkService"))
    {
        return None;
    }

    let direction = match log
        .get("callDirection")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "incoming" => CallDirection::Incoming,
        "outgoing" => CallDirection::Outgoing,
        _ => CallDirection::Unknown,
    };

    let state = match log
        .get("callState")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "missed" => CallState::Missed,
        "accepted" => CallState::Accepted,
        "declined" => CallState::Declined,
        "acceptedelsewhere" => CallState::AcceptedElsewhere,
        _ => CallState::Unknown,
    };

    let call_type = log
        .get("callType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let thread_id = log
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .map(str::to_owned);

    let originator = log.get("originatorParticipant").and_then(parse_participant);
    let target = log.get("targetParticipant").and_then(parse_participant);
    let participants: Vec<CallParticipant> = log
        .get("participantList")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(parse_participant)
                .filter(|p| {
                    !is_bot_mri(&p.raw_id)
                        && (owner_guid.is_none() || p.person_id.as_deref() != owner_guid)
                })
                .collect()
        })
        .unwrap_or_default();

    // Filter empty outgoing records (matches reduceCallHistoryMessages::isOutgoingCallWithNoTarget).
    if direction == CallDirection::Outgoing && target.is_none() && participants.is_empty() {
        return None;
    }

    let is_group = call_type.eq_ignore_ascii_case("multiparty")
        || thread_id.as_deref().is_some_and(|t| t.contains("@thread.v2"))
        || participants.len() > 1;

    let peer = if is_group {
        None
    } else {
        match direction {
            CallDirection::Outgoing => target
                .as_ref()
                .filter(|p| owner_guid.is_none() || p.person_id.as_deref() != owner_guid)
                .or_else(|| participants.first())
                .or(originator.as_ref()),
            CallDirection::Incoming | CallDirection::Unknown => originator
                .as_ref()
                .filter(|p| owner_guid.is_none() || p.person_id.as_deref() != owner_guid)
                .or_else(|| participants.first())
                .or(target.as_ref()),
        }
    };

    let peer_id = peer.and_then(|p| p.person_id.clone());
    let peer_name = if is_group {
        join_participant_names(&participants, originator.as_ref(), owner_guid)
    } else {
        peer.map(|p| p.display_name.clone()).unwrap_or_default()
    };

    let start_raw = log
        .get("startTime")
        .and_then(Value::as_str)
        .or_else(|| message.get("originalarrivaltime").and_then(Value::as_str))
        .or_else(|| message.get("composetime").and_then(Value::as_str))
        .unwrap_or_default();
    let start_dt = chrono::DateTime::parse_from_rfc3339(start_raw).ok();
    let start_ms = start_dt
        .map(|dt| dt.timestamp_millis())
        .or_else(|| id.parse::<i64>().ok())
        .unwrap_or(0);
    let date_label = start_dt
        .map(|dt| format_date_label(dt.with_timezone(&Local), today))
        .unwrap_or_default();

    let duration_secs = compute_duration_secs(log, message, direction, state);
    let duration_label = duration_secs.map(format_duration).unwrap_or_default();

    Some(CallHistoryItem {
        id,
        call_id,
        direction,
        state,
        is_group,
        originator,
        target,
        participants,
        peer_id,
        peer_name,
        thread_id,
        start_ms,
        duration_secs,
        date_label,
        duration_label,
    })
}

fn compute_duration_secs(
    log: &Value,
    message: &Value,
    direction: CallDirection,
    state: CallState,
) -> Option<u64> {
    if direction == CallDirection::Incoming && matches!(state, CallState::Missed | CallState::Declined) {
        return None;
    }
    if let Some(secs) = message
        .pointer("/properties/durationInSeconds")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f.round() as u64))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .filter(|s| *s > 0)
    {
        return Some(secs);
    }
    let connect_raw = log.get("connectTime").and_then(Value::as_str)?;
    let end_raw = log.get("endTime").and_then(Value::as_str)?;
    let connect = chrono::DateTime::parse_from_rfc3339(connect_raw).ok()?;
    let end = chrono::DateTime::parse_from_rfc3339(end_raw).ok()?;
    let delta = (end - connect).num_seconds();
    (delta > 0).then_some(delta as u64)
}

fn join_participant_names(
    participants: &[CallParticipant],
    originator: Option<&CallParticipant>,
    owner_guid: Option<&str>,
) -> String {
    let mut names: Vec<String> = Vec::new();
    for p in participants {
        if owner_guid.is_some() && p.person_id.as_deref() == owner_guid {
            continue;
        }
        let trimmed = p.display_name.trim();
        if !trimmed.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
            names.push(trimmed.to_owned());
        }
        if names.len() >= 3 {
            break;
        }
    }
    if names.is_empty() {
        if let Some(orig) = originator {
            if owner_guid.is_none() || orig.person_id.as_deref() != owner_guid {
                let trimmed = orig.display_name.trim();
                if !trimmed.is_empty() {
                    names.push(trimmed.to_owned());
                }
            }
        }
    }
    names.join(", ")
}

/// Collect distinct non-owner user GUIDs referenced in call history whose display names are missing.
pub fn missing_person_ids(items: &[CallHistoryItem], owner_id: &str, limit: usize) -> Vec<String> {
    let owner_guid = crate::avatars::person_id(owner_id);
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    let mut check = |p: &CallParticipant| {
        if p.display_name.trim().is_empty() {
            if let Some(id) = &p.person_id {
                if owner_guid.as_deref() == Some(id.as_str()) {
                    return;
                }
                if seen.insert(id.clone()) && missing.len() < limit {
                    missing.push(id.clone());
                }
            }
        }
    };
    for item in items {
        if let Some(orig) = &item.originator {
            check(orig);
        }
        if let Some(tgt) = &item.target {
            check(tgt);
        }
        for p in &item.participants {
            check(p);
        }
    }
    missing
}

/// Fill in resolved display names from Graph `/users/{id}?$select=displayName`.
pub fn apply_resolved_names(
    items: &mut [CallHistoryItem],
    resolved: &HashMap<String, String>,
    owner_id: &str,
) {
    if resolved.is_empty() {
        return;
    }
    let owner_guid = crate::avatars::person_id(owner_id);
    let fill = |p: &mut CallParticipant| {
        if p.display_name.trim().is_empty() {
            if let Some(id) = &p.person_id {
                if let Some(name) = resolved.get(id) {
                    p.display_name = name.clone();
                }
            }
        }
    };
    for item in items {
        if let Some(orig) = item.originator.as_mut() {
            fill(orig);
        }
        if let Some(tgt) = item.target.as_mut() {
            fill(tgt);
        }
        for p in &mut item.participants {
            fill(p);
        }
        if item.peer_name.trim().is_empty() {
            if item.is_group {
                item.peer_name = join_participant_names(
                    &item.participants,
                    item.originator.as_ref(),
                    owner_guid.as_deref(),
                );
            } else if let Some(id) = &item.peer_id {
                if let Some(name) = resolved.get(id) {
                    item.peer_name = name.clone();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_call_logs_direction_missed_duration_group_and_filters() {
        let owner = "99999999-9999-4999-8999-999999999999";
        let body = json!({
            "messages": [
                {
                    "id": "1796900000001",
                    "properties": {
                        "call-log": {
                            "callId": "call-missed-1",
                            "callDirection": "incoming",
                            "callState": "missed",
                            "callType": "twoParty",
                            "sessionType": "default",
                            "startTime": "2026-12-09T15:00:00Z",
                            "originatorParticipant": {
                                "id": "8:orgid:11111111-1111-4111-8111-111111111111",
                                "displayName": "Ana Paula",
                                "type": "default"
                            },
                            "targetParticipant": {
                                "id": format!("8:orgid:{owner}"),
                                "displayName": "Alex Silva"
                            }
                        }
                    }
                },
                {
                    "id": "1796890000002",
                    "properties": {
                        "call-log": "{\"callId\":\"call-group-1\",\"callDirection\":\"incoming\",\"callState\":\"accepted\",\"callType\":\"multiParty\",\"sessionType\":\"default\",\"threadId\":\"19:meeting123@thread.v2\",\"startTime\":\"2026-12-09T12:00:00Z\",\"connectTime\":\"2026-12-09T12:00:10Z\",\"endTime\":\"2026-12-09T12:14:55Z\",\"originatorParticipant\":{\"id\":\"8:orgid:22222222-2222-4222-8222-222222222222\",\"displayName\":\"Bruno Costa\"},\"participantList\":[{\"id\":\"8:orgid:22222222-2222-4222-8222-222222222222\",\"displayName\":\"Bruno Costa\"},{\"id\":\"8:orgid:33333333-3333-4333-8333-333333333333\",\"displayName\":\"\"}]}"
                    }
                },
                {
                    "id": "1796880000003",
                    "properties": {
                        "call-log": {
                            "callId": "call-screen-ignored",
                            "callDirection": "outgoing",
                            "callState": "accepted",
                            "callType": "twoParty",
                            "sessionType": "screenSharing",
                            "startTime": "2026-12-08T10:00:00Z",
                            "targetParticipant": {
                                "id": "8:orgid:11111111-1111-4111-8111-111111111111",
                                "displayName": "Ana Paula"
                            }
                        }
                    }
                },
                {
                    "id": "1796870000004",
                    "properties": {
                        "call-log": {
                            "callId": "call-out-1",
                            "callDirection": "outgoing",
                            "callState": "accepted",
                            "callType": "twoParty",
                            "sessionType": "default",
                            "startTime": "2026-12-07T10:00:00Z",
                            "connectTime": "2026-12-07T10:00:05Z",
                            "endTime": "2026-12-07T10:00:20Z",
                            "originatorParticipant": { "id": format!("8:orgid:{owner}") },
                            "targetParticipant": {
                                "id": "8:orgid:44444444-4444-4444-8444-444444444444",
                                "displayName": "Carlos Lima"
                            }
                        }
                    }
                }
            ],
            "_metadata": {
                "backwardLink": "https://amer.ng.msg.teams.microsoft.com/v1/users/ME/conversations/48:calllogs/messages?startTime=1"
            }
        });

        let (mut items, back) = parse_call_history_page(&body, owner);
        assert!(back.is_some());
        assert_eq!(items.len(), 3); // screenSharing filtered out

        // Newest first: missed 1:1 -> group -> outgoing
        assert!(items[0].is_missed());
        assert_eq!(items[0].title(None), "Ana Paula");
        assert_eq!(items[0].duration_secs, None);
        assert!(items[0].matches_filter(CallHistoryFilter::Missed));
        assert!(items[0].matches_filter(CallHistoryFilter::Incoming));
        assert!(!items[0].matches_filter(CallHistoryFilter::Outgoing));

        assert!(items[1].is_group);
        assert_eq!(items[1].duration_secs, Some(14 * 60 + 45));
        assert_eq!(items[1].duration_label, "14min 45s");
        assert_eq!(items[1].title(Some("Release Sync")), "Release Sync");

        // Missing participant displayName is collected (excluding owner) and filled cleanly
        let missing = missing_person_ids(&items, owner, 10);
        assert_eq!(missing, vec!["33333333-3333-4333-8333-333333333333"]);
        let mut resolved = HashMap::new();
        resolved.insert(
            "33333333-3333-4333-8333-333333333333".into(),
            "Daniela Souza".into(),
        );
        apply_resolved_names(&mut items, &resolved, owner);
        assert_eq!(items[1].participants[1].display_name, "Daniela Souza");

        assert!(items[2].is_outgoing());
        assert_eq!(items[2].title(None), "Carlos Lima");
        assert_eq!(items[2].duration_label, "15s");
    }
}
