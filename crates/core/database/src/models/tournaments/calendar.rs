//! "Add to calendar": an iCalendar file (RFC 5545) with the tournament and
//! a person's scheduled matches. Times are written in UTC, so every
//! calendar shows them in its viewer's own time zone.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_models::v0::Tournament;

/// One event of the file
pub struct CalendarEvent {
    pub uid: String,
    pub title: String,
    pub start: Timestamp,
    pub end: Timestamp,
    pub description: String,
}

/// `20261207T180000Z`
pub fn ics_time(time: Timestamp) -> String {
    let iso = serde_json::to_value(time)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let mut out: String = iso
        .chars()
        .take(19)
        .filter(|c| *c != '-' && *c != ':')
        .collect();
    out.push('Z');
    out
}

/// Text as iCalendar wants it: backslash, semicolon, comma and line breaks
/// escaped, no control characters
pub fn ics_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Lines longer than 75 octets continue on the next line after a space
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut length = 0;
    for c in line.chars() {
        let n = c.len_utf8();
        if length + n > 75 {
            out.push_str("\r\n ");
            length = 1;
        }
        out.push(c);
        length += n;
    }
    out
}

/// The tournament itself (three hours from its start, or until it ended)
pub fn tournament_event(t: &Tournament, link: &str) -> CalendarEvent {
    CalendarEvent {
        uid: format!("tournament-{}@zrzur", t.id),
        title: format!("{} ({})", t.name, t.game.name),
        start: t.starts_at,
        end: t
            .ended_at
            .filter(|end| *end > t.starts_at)
            .unwrap_or(t.starts_at + Duration::hours(3)),
        description: link.to_string(),
    }
}

/// A whole calendar file
pub fn calendar(events: &[CalendarEvent], now: Timestamp) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Zrzur//Tournaments//EN".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
    ];
    for event in events {
        lines.push("BEGIN:VEVENT".into());
        lines.push(format!("UID:{}", event.uid));
        lines.push(format!("DTSTAMP:{}", ics_time(now)));
        lines.push(format!("DTSTART:{}", ics_time(event.start)));
        lines.push(format!("DTEND:{}", ics_time(event.end)));
        lines.push(format!("SUMMARY:{}", ics_text(&event.title)));
        if !event.description.is_empty() {
            lines.push(format!("DESCRIPTION:{}", ics_text(&event.description)));
        }
        lines.push("END:VEVENT".into());
    }
    lines.push("END:VCALENDAR".into());
    let mut out = String::new();
    for line in lines {
        out.push_str(&fold(&line));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_utc_and_text_is_escaped() {
        let time = Timestamp::parse("2026-12-07T18:30:05.123Z").unwrap();
        assert_eq!(ics_time(time), "20261207T183005Z");
        assert_eq!(ics_text("a,b;c\\d\ne"), "a\\,b\\;c\\\\d\\ne");
    }

    #[test]
    fn a_file_has_its_events_and_short_lines() {
        let start = Timestamp::parse("2026-12-07T18:00:00Z").unwrap();
        let file = calendar(
            &[CalendarEvent {
                uid: "x@zrzur".into(),
                title: "كأس الربيع ".repeat(10),
                start,
                end: start + Duration::hours(1),
                description: String::new(),
            }],
            start,
        );
        assert!(file.starts_with("BEGIN:VCALENDAR\r\n"));
        assert!(file.ends_with("END:VCALENDAR\r\n"));
        assert!(file.contains("DTSTART:20261207T180000Z\r\n"));
        assert!(file.contains("DTEND:20261207T190000Z\r\n"));
        assert!(file.split("\r\n").all(|line| line.len() <= 75));
    }
}
