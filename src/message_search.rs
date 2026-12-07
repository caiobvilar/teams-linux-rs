//! Conversation and global-search matching. Each field is normalized on its
//! own so a term cannot match across the boundary of two fields.
use super::{AppMessage, semibold};
use crate::appearance::{ui_text, Tone};
use crate::graph::{GraphMessage, MessageSearchResult};
use iced::widget::{row, text};
use iced::Element;
use std::collections::HashSet;
use std::ops::Range;

pub(crate) fn global_search_query_ready(query: &str, demo_mode: bool) -> bool {
    let len = query.trim().chars().count();
    !demo_mode && (2..=256).contains(&len)
}

pub(crate) fn global_people_result_is_current(
    result_epoch: u64,
    result_sequence: u64,
    result_query: &str,
    session_epoch: u64,
    current_sequence: u64,
    current_query: &str,
) -> bool {
    result_epoch == session_epoch
        && result_sequence == current_sequence
        && result_query == current_query.trim()
}

pub(crate) fn merge_global_message_results(
    current: &mut Vec<MessageSearchResult>,
    incoming: Vec<MessageSearchResult>,
) {
    let mut seen = current
        .iter()
        .map(|hit| (hit.chat_id.clone(), hit.message_id.clone()))
        .collect::<HashSet<_>>();
    for hit in incoming {
        if seen.insert((hit.chat_id.clone(), hit.message_id.clone())) {
            current.push(hit);
        }
    }
}

pub(crate) fn message_search_match_indices(messages: &[GraphMessage], query: &str) -> Vec<usize> {
    let terms = crate::message_body::search_terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| message_matches_search(message, &terms).then_some(index))
        .collect()
}

pub(crate) fn message_matches_search(message: &GraphMessage, terms: &[String]) -> bool {
    if terms.is_empty() {
        return false;
    }

    let optional_field_len = |value: Option<&str>| value.map_or(0, str::len);
    let forwarded_capacity = message.forwarded.as_ref().map_or(0, |forwarded| {
        optional_field_len(forwarded.author.as_deref())
            .saturating_add(optional_field_len(forwarded.subject.as_deref()))
            .saturating_add(forwarded.content.len())
    });
    let quoted_capacity = optional_field_len(message.quoted_author.as_deref())
        .saturating_add(optional_field_len(message.quoted_body.as_deref()));
    let mut normalized = String::with_capacity(
        message
            .body
            .len()
            .saturating_add(message.author.len())
            .saturating_add(
                message
                    .files
                    .iter()
                    .map(|file| file.name.len())
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(forwarded_capacity)
            .saturating_add(quoted_capacity),
    );
    let mut fields = Vec::with_capacity(5 + message.files.len());
    append_normalized_search_field(&mut normalized, &mut fields, &message.body);
    append_normalized_search_field(&mut normalized, &mut fields, &message.author);
    for file in &message.files {
        append_normalized_search_field(&mut normalized, &mut fields, &file.name);
    }
    if let Some(forwarded) = &message.forwarded {
        if let Some(author) = &forwarded.author {
            append_normalized_search_field(&mut normalized, &mut fields, author);
        }
        if let Some(subject) = &forwarded.subject {
            append_normalized_search_field(&mut normalized, &mut fields, subject);
        }
        append_normalized_search_field(&mut normalized, &mut fields, &forwarded.content);
    }
    if let Some(quoted_author) = &message.quoted_author {
        append_normalized_search_field(&mut normalized, &mut fields, quoted_author);
    }
    if let Some(quoted_body) = &message.quoted_body {
        append_normalized_search_field(&mut normalized, &mut fields, quoted_body);
    }
    terms.iter().all(|term| {
        fields
            .iter()
            .any(|field| normalized[field.start..field.end].contains(term.as_str()))
    })
}

pub(crate) fn append_normalized_search_field(
    normalized: &mut String,
    fields: &mut Vec<Range<usize>>,
    value: &str,
) {
    let start = normalized.len();
    for character in value.chars() {
        normalized.extend(character.to_lowercase());
    }
    if normalized.len() > start {
        fields.push(start..normalized.len());
    }
}

pub(crate) fn newest_unloaded_search_match(
    messages: &[GraphMessage],
    loaded_ids: &HashSet<String>,
    query: &str,
) -> Option<String> {
    let terms = crate::message_body::search_terms(query);
    if terms.is_empty() {
        return None;
    }
    messages
        .iter()
        .filter(|message| {
            !message.id.is_empty()
                && !loaded_ids.contains(&message.id)
                && message_matches_search(message, &terms)
        })
        .max_by(|left, right| {
            left.timestamp
                .cmp(&right.timestamp)
                .then_with(|| left.id.cmp(&right.id))
        })
        .map(|message| message.id.clone())
}

pub(crate) fn message_search_selected_index(
    messages: &[GraphMessage],
    matches: &[usize],
    selected_message_id: Option<&str>,
    fallback: usize,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    selected_message_id
        .and_then(|selected_id| {
            matches.iter().position(|message_index| {
                messages
                    .get(*message_index)
                    .is_some_and(|message| message.id == selected_id)
            })
        })
        .or(Some(fallback.min(matches.len() - 1)))
}

pub(crate) fn search_highlight_spans(text: &str, query: &str) -> Vec<(String, bool)> {
    let needle: Vec<char> = query.trim().chars().collect();
    if needle.is_empty() {
        return vec![(text.to_owned(), false)];
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut parts = Vec::new();
    let mut index = 0;
    let mut plain_start = 0;
    while index < chars.len() {
        let hit = index + needle.len() <= chars.len()
            && chars[index..index + needle.len()]
                .iter()
                .zip(&needle)
                .all(|((_, letter), expected)| letter.to_lowercase().eq(expected.to_lowercase()));
        if hit {
            if index > plain_start {
                parts.push((text[chars[plain_start].0..chars[index].0].to_owned(), false));
            }
            let end = if index + needle.len() == chars.len() {
                text.len()
            } else {
                chars[index + needle.len()].0
            };
            parts.push((text[chars[index].0..end].to_owned(), true));
            index += needle.len();
            plain_start = index;
        } else {
            index += 1;
        }
    }
    if plain_start < chars.len() {
        parts.push((text[chars[plain_start].0..].to_owned(), false));
    }
    if parts.is_empty() {
        parts.push((String::new(), false));
    }
    parts
}

pub(crate) fn search_result_date(timestamp: &str) -> String {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return parsed.format("%d/%m").to_string();
    }
    let date = timestamp.split('T').next().unwrap_or(timestamp);
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(month), Some(day)) if month.len() == 2 && day.len() == 2 => {
            format!("{day}/{month}")
        }
        _ => String::new(),
    }
}

pub(crate) fn highlighted_line<'a>(value: &str, query: &str, size: f32) -> Element<'a, AppMessage> {
    let mut line = row![].spacing(0);
    for (piece, hit) in search_highlight_spans(value, query) {
        if piece.is_empty() {
            continue;
        }
        let mut label = text(piece).size(size).style(ui_text(Tone::Text));
        if hit {
            label = label.font(semibold());
        }
        line = line.push(label);
    }
    line.into()
}
