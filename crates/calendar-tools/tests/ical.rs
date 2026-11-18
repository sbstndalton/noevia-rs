#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
//! The content-line reader/writer, new objects, updates and completion (synthetic QA data).

use calendar_tools::ical::{
    self, escape_text, fold, parse_line, split_structured, unescape_text, unfold, Property,
    FOLD_OCTETS,
};
use calendar_tools::objects::{
    check_event_for_delete, complete_todo, contact_of, events_of, new_event, new_object_href,
    new_todo, todos_of, update_event, EventChanges, EventFields, Timing, TodoFields, PRODID,
    REPEATING_EVENT_TIME, REPEATING_TODO,
};
use calendar_tools::time::{Date, Moment, Utc};

fn crlf(lines: &[&str]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

fn utc(text: &str) -> Utc {
    Utc::parse_rfc3339(text).unwrap()
}

/// A repeating QA event with a time zone, an alarm, an unknown property and one moved occurrence.
const STANDUP: &[&str] = &[
    "BEGIN:VCALENDAR",
    "VERSION:2.0",
    "PRODID:-//QA//fixture//EN",
    "BEGIN:VTIMEZONE",
    "TZID:Europe/Berlin",
    "BEGIN:STANDARD",
    "DTSTART:19701025T030000",
    "TZOFFSETFROM:+0200",
    "TZOFFSETTO:+0100",
    "END:STANDARD",
    "END:VTIMEZONE",
    "BEGIN:VEVENT",
    "UID:qa-standup-1",
    "DTSTAMP:20261101T080000Z",
    "DTSTART;TZID=Europe/Berlin:20261116T093000",
    "DTEND;TZID=Europe/Berlin:20261116T094500",
    "SUMMARY:QA standup & review",
    "LOCATION:Room QA\\, 2nd floor",
    "RRULE:FREQ=WEEKLY;BYDAY=MO",
    "X-QA-CUSTOM;X-PARAM=\"a:b;c\":kept value\\, as is",
    "ATTENDEE;CN=\"QA, Person\";ROLE=REQ-PARTICIPANT:mailto:qa-user@example.test",
    "BEGIN:VALARM",
    "ACTION:DISPLAY",
    "TRIGGER:-PT10M",
    "DESCRIPTION:QA reminder",
    "END:VALARM",
    "END:VEVENT",
    "BEGIN:VEVENT",
    "UID:qa-standup-1",
    "RECURRENCE-ID;TZID=Europe/Berlin:20261123T093000",
    "DTSTART;TZID=Europe/Berlin:20261123T100000",
    "DTEND;TZID=Europe/Berlin:20261123T101500",
    "SUMMARY:QA standup (moved)",
    "END:VEVENT",
    "END:VCALENDAR",
];

const TODO: &[&str] = &[
    "BEGIN:VCALENDAR",
    "VERSION:2.0",
    "PRODID:-//QA//fixture//EN",
    "BEGIN:VTODO",
    "UID:qa-follow-up",
    "DTSTAMP:20261101T080000Z",
    "SUMMARY:QA follow-up",
    "DUE;VALUE=DATE:20261120",
    "STATUS:NEEDS-ACTION",
    "PERCENT-COMPLETE:40",
    "X-QA-ORDER:3",
    "END:VTODO",
    "END:VCALENDAR",
];

#[test]
fn text_escaping_round_trips() {
    let text = "QA \\ standup; daily, room 2\nsecond line";
    let escaped = escape_text(text);
    assert_eq!(escaped, "QA \\\\ standup\\; daily\\, room 2\\nsecond line");
    assert_eq!(unescape_text(&escaped), text);
    assert_eq!(unescape_text("a\\Nb"), "a\nb");
    assert_eq!(unescape_text("a\\:b"), "a:b");
    assert_eq!(unescape_text("trailing\\"), "trailing\\");
    assert_eq!(escape_text("a\r\nb\rc"), "a\\nb\\nc");
    assert_eq!(escape_text("tab\there\u{7}"), "tab\there");
}

#[test]
fn structured_values_split_on_unescaped_separators() {
    assert_eq!(
        split_structured("One;QA;;Dr.;", ';'),
        ["One", "QA", "", "Dr.", ""]
    );
    assert_eq!(
        split_structured("QA\\; Org;Testing", ';'),
        ["QA; Org", "Testing"]
    );
}

#[test]
fn lines_parse_with_quoted_parameters() {
    let p = parse_line(
        "ATTENDEE;CN=\"QA, Person: one\";ROLE=REQ-PARTICIPANT;DELEGATED-TO=\"mailto:a@example.test\",\"mailto:b@example.test\":mailto:qa-user@example.test",
    )
    .unwrap();
    assert_eq!(p.name, "ATTENDEE");
    assert_eq!(p.param("cn"), Some("QA, Person: one"));
    assert_eq!(p.param("ROLE"), Some("REQ-PARTICIPANT"));
    assert_eq!(
        p.params[2].values,
        ["mailto:a@example.test", "mailto:b@example.test"]
    );
    assert_eq!(p.value, "mailto:qa-user@example.test");

    let grouped = parse_line("item1.EMAIL;TYPE=INTERNET:qa-user@example.test").unwrap();
    assert_eq!(grouped.base_name(), "EMAIL");
    assert!(grouped.is("email"));

    let bare = parse_line("TEL;HOME:+1 555 0100").unwrap();
    assert_eq!(bare.params[0].name, "HOME");
    assert!(bare.params[0].values.is_empty());

    for bad in [
        "NO COLON HERE",
        ":value",
        "BAD NAME:x",
        "X;=v:x",
        "X;P=\"unclosed:x",
        "X;P=\"q\"tail:x",
    ] {
        assert!(parse_line(bad).is_none(), "{bad}");
    }
}

#[test]
fn built_parameters_are_quoted_when_needed() {
    let p = Property::new("X-QA", "v")
        .with_param("X-P", "a:b")
        .with_param("X-Q", "plain")
        .with_param("X-R", "bad\"quote");
    assert_eq!(p.line(), "X-QA;X-P=\"a:b\";X-Q=plain;X-R=badquote:v");
    assert!(!p.is_as_read());
}

#[test]
fn folding_keeps_lines_within_75_octets_and_round_trips() {
    let line = format!("DESCRIPTION:{}", "q".repeat(200));
    let folded = fold(&line);
    let physical: Vec<&str> = folded.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert!(physical.len() > 2);
    assert_eq!(physical[0].len(), FOLD_OCTETS);
    for (i, l) in physical.iter().enumerate() {
        assert!(l.len() <= FOLD_OCTETS, "{l}");
        assert_eq!(i > 0, l.starts_with(' '));
    }
    assert!(folded.ends_with("\r\n"));
    assert_eq!(unfold(&folded).unwrap(), [line]);

    // A short line is not folded.
    assert_eq!(fold("SUMMARY:QA"), "SUMMARY:QA\r\n");
    let exact = format!("X:{}", "q".repeat(FOLD_OCTETS - 2));
    assert_eq!(fold(&exact), format!("{exact}\r\n"));
}

#[test]
fn folding_never_splits_a_multibyte_character() {
    // 74 ASCII octets, then a two-octet character that would end at octet 76.
    let two = format!("DESCRIPTION:{}é and more", "a".repeat(62));
    // A four-octet character straddling the cut of a continuation line.
    let four = format!("SUMMARY:{}😀😀😀{}", "b".repeat(140), "c".repeat(30));
    // Only multibyte characters.
    let all = format!("LOCATION:{}", "ü".repeat(120));
    for line in [two.clone(), four, all] {
        let folded = fold(&line);
        for physical in folded.split("\r\n").filter(|l| !l.is_empty()) {
            assert!(physical.len() <= FOLD_OCTETS, "{physical}");
        }
        assert_eq!(unfold(&folded).unwrap(), std::slice::from_ref(&line));
        let objects = ical::parse(&format!("BEGIN:VEVENT\r\n{folded}END:VEVENT\r\n")).unwrap();
        assert_eq!(objects[0].properties[0].line(), line);
    }
    let folded = fold(&two);
    let first = folded.split("\r\n").next().unwrap();
    assert_eq!(first.len(), 74, "the cut moves back before é");
    assert!(folded.contains("\r\n é and more"));
}

#[test]
fn unfolding_takes_crlf_lf_space_and_tab() {
    let text = "BEGIN:VEVENT\nSUMMARY:QA \n stand\r\n\tup\r\n\r\nEND:VEVENT";
    let lines = unfold(text).unwrap();
    assert_eq!(lines, ["BEGIN:VEVENT", "SUMMARY:QA standup", "END:VEVENT"]);
}

#[test]
fn malformed_objects_are_refused() {
    let cases = [
        "BEGIN:VCALENDAR\r\nEND:VEVENT\r\n".to_owned(),
        "BEGIN:VCALENDAR\r\n".to_owned(),
        "SUMMARY:outside\r\n".to_owned(),
        "END:VCALENDAR\r\n".to_owned(),
        "BEGIN:VCALENDAR\r\nnot a line\r\nEND:VCALENDAR\r\n".to_owned(),
        "BEGIN:\r\nEND:\r\n".to_owned(),
        String::new(),
        format!(
            "{}{}",
            "BEGIN:X\r\n".repeat(ical::MAX_DEPTH + 1),
            "END:X\r\n".repeat(ical::MAX_DEPTH + 1)
        ),
        format!(
            "BEGIN:VCALENDAR\r\nX-QA:{}\r\nEND:VCALENDAR\r\n",
            "q".repeat(ical::MAX_OBJECT_BYTES)
        ),
    ];
    for text in &cases {
        assert!(
            ical::parse(text).is_err(),
            "{}",
            &text[..text.len().min(60)]
        );
    }
    // Exactly the deepest nesting allowed.
    let deepest = format!(
        "{}{}",
        "BEGIN:X\r\n".repeat(ical::MAX_DEPTH),
        "END:X\r\n".repeat(ical::MAX_DEPTH)
    );
    assert!(ical::parse(&deepest).is_ok());
}

#[test]
fn an_object_read_and_written_back_keeps_every_line() {
    let text = crlf(STANDUP);
    let top = ical::parse(&text).unwrap();
    assert_eq!(ical::write_all(&top), text);
    // LF-only input comes back with CRLF.
    let lf = STANDUP.join("\n");
    assert_eq!(ical::write_all(&ical::parse(&lf).unwrap()), text);
}

#[test]
fn events_show_the_master_once_with_its_zone_and_repeats() {
    let events = events_of(&crlf(STANDUP)).unwrap();
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert_eq!(e.uid.as_deref(), Some("qa-standup-1"));
    assert_eq!(e.summary.as_deref(), Some("QA standup & review"));
    assert_eq!(e.location.as_deref(), Some("Room QA, 2nd floor"));
    let start = e.start.as_ref().unwrap();
    assert_eq!(start.shown, "2026-11-16T09:30:00");
    assert_eq!(start.tz.as_deref(), Some("Europe/Berlin"));
    assert!(!start.date_only);
    assert_eq!(e.end.as_ref().unwrap().shown, "2026-11-16T09:45:00");
    assert!(e.repeats);

    // Only an override (the master is elsewhere): it is shown.
    let only_override = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-x",
        "RECURRENCE-ID:20261123T090000Z",
        "DTSTART:20261123T100000Z",
        "DURATION:PT15M",
        "SUMMARY:QA moved",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    let events = events_of(&only_override).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].start.as_ref().unwrap().shown,
        "2026-11-23T10:00:00Z"
    );
    assert_eq!(events[0].duration.as_deref(), Some("PT15M"));
    assert!(!events[0].repeats);
}

#[test]
fn new_event_objects_are_exact() {
    let fields = EventFields {
        summary: "QA standup, daily".into(),
        timing: Timing::Timed {
            start: utc("2026-11-16T08:00:00Z"),
            end: utc("2026-11-16T08:30:00Z"),
        },
        location: Some("QA room".into()),
        description: Some("Line one\nLine two".into()),
    };
    let text = new_event(&fields, "qa-uid-1", utc("2026-11-15T12:00:00Z")).unwrap();
    assert_eq!(
        text,
        crlf(&[
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//noevia//calendar-tools//EN",
            "BEGIN:VEVENT",
            "UID:qa-uid-1",
            "DTSTAMP:20261115T120000Z",
            "DTSTART:20261116T080000Z",
            "DTEND:20261116T083000Z",
            "SUMMARY:QA standup\\, daily",
            "LOCATION:QA room",
            "DESCRIPTION:Line one\\nLine two",
            "END:VEVENT",
            "END:VCALENDAR",
        ])
    );
    assert_eq!(PRODID, "-//noevia//calendar-tools//EN");

    let all_day = EventFields {
        summary: "QA offsite".into(),
        timing: Timing::AllDay {
            first: Date::parse("2026-11-18").unwrap(),
            last: Date::parse("2026-11-19").unwrap(),
        },
        location: None,
        description: None,
    };
    let text = new_event(&all_day, "qa-uid-2", utc("2026-11-15T12:00:00Z")).unwrap();
    assert!(text.contains("\r\nDTSTART;VALUE=DATE:20261118\r\nDTEND;VALUE=DATE:20261120\r\n"));
    assert!(!text.contains("LOCATION"));
    let shown = events_of(&text).unwrap();
    assert!(shown[0].start.as_ref().unwrap().date_only);
    assert_eq!(shown[0].start.as_ref().unwrap().shown, "2026-11-18");

    for bad in ["", "../qa", "qa/uid", ".qa", "qa uid", "qa\r\nX:y"] {
        assert!(
            new_event(&fields, bad, utc("2026-11-15T12:00:00Z")).is_err(),
            "{bad:?}"
        );
    }
    let last_day = EventFields {
        timing: Timing::AllDay {
            first: Date::parse("9999-12-31").unwrap(),
            last: Date::parse("9999-12-31").unwrap(),
        },
        ..all_day
    };
    assert!(new_event(&last_day, "qa-uid-3", utc("2026-11-15T12:00:00Z")).is_err());
}

#[test]
fn long_values_in_new_objects_are_folded() {
    let fields = EventFields {
        summary: "QA ".repeat(60),
        timing: Timing::Timed {
            start: utc("2026-11-16T08:00:00Z"),
            end: utc("2026-11-16T08:30:00Z"),
        },
        location: None,
        description: Some("ö".repeat(100)),
    };
    let text = new_event(&fields, "qa-uid-4", utc("2026-11-15T12:00:00Z")).unwrap();
    for physical in text.split("\r\n") {
        assert!(physical.len() <= FOLD_OCTETS, "{physical}");
    }
    let shown = events_of(&text).unwrap();
    assert_eq!(shown[0].summary.as_deref(), Some("QA ".repeat(60).as_str()));
    assert_eq!(
        shown[0].description.as_deref(),
        Some("ö".repeat(100).as_str())
    );
}

#[test]
fn new_todo_objects_are_exact() {
    let todo = TodoFields {
        summary: "QA follow-up".into(),
        due: Some(Moment::Date(Date::parse("2026-11-20").unwrap())),
    };
    assert_eq!(
        new_todo(&todo, "qa-todo-1", utc("2026-11-15T12:00:00Z")).unwrap(),
        crlf(&[
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//noevia//calendar-tools//EN",
            "BEGIN:VTODO",
            "UID:qa-todo-1",
            "DTSTAMP:20261115T120000Z",
            "SUMMARY:QA follow-up",
            "DUE;VALUE=DATE:20261120",
            "STATUS:NEEDS-ACTION",
            "END:VTODO",
            "END:VCALENDAR",
        ])
    );
    let timed = TodoFields {
        summary: "QA follow-up".into(),
        due: Some(Moment::Time(utc("2026-11-20T16:00:00Z"))),
    };
    let text = new_todo(&timed, "qa-todo-2", utc("2026-11-15T12:00:00Z")).unwrap();
    assert!(text.contains("\r\nDUE:20261120T160000Z\r\n"));
    let none = TodoFields {
        summary: "QA follow-up".into(),
        due: None,
    };
    assert!(!new_todo(&none, "qa-todo-3", utc("2026-11-15T12:00:00Z"))
        .unwrap()
        .contains("DUE"));
}

#[test]
fn new_object_hrefs() {
    assert_eq!(
        new_object_href("personal/", "qa-uid-1").unwrap(),
        "personal/qa-uid-1.ics"
    );
    assert_eq!(
        new_object_href("def-calendar", "qa-uid-1@example.test").unwrap(),
        "def-calendar/qa-uid-1@example.test.ics"
    );
    assert!(new_object_href("personal/", "../x").is_err());
    assert!(new_object_href("personal/", "").is_err());
    assert!(new_object_href("/remote.php/dav/calendars/qa-user/personal/", "qa").is_err());
    assert!(new_object_href("personal/qa.ics", "qa").is_err());
}

#[test]
fn update_changes_only_the_named_fields() {
    let original = crlf(STANDUP);
    let changes = EventChanges {
        summary: Some("QA standup v2; short".into()),
        location: Some(String::new()),
        ..EventChanges::default()
    };
    let updated = update_event(&original, &changes).unwrap();
    let expected: Vec<String> = STANDUP
        .iter()
        .filter(|l| !l.starts_with("LOCATION:"))
        .map(|l| {
            if *l == "SUMMARY:QA standup & review" {
                "SUMMARY:QA standup v2\\; short".to_owned()
            } else {
                (*l).to_owned()
            }
        })
        .collect();
    assert_eq!(unfold(&updated).unwrap(), expected);
    // The unknown property, its quoted parameter, the alarm, the zone and the override are
    // byte for byte as they were.
    assert!(updated.contains("\r\nX-QA-CUSTOM;X-PARAM=\"a:b;c\":kept value\\, as is\r\n"));
    assert!(updated.contains("\r\nSUMMARY:QA standup (moved)\r\n"));
}

#[test]
fn update_timing_replaces_start_end_and_duration_in_place() {
    let original = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-1on1",
        "DTSTART;TZID=Europe/Berlin:20261116T093000",
        "DURATION:PT30M",
        "SUMMARY:QA 1:1",
        "X-QA-AFTER:kept",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    let timed = EventChanges {
        timing: Some(Timing::Timed {
            start: utc("2026-11-17T08:00:00Z"),
            end: utc("2026-11-17T08:45:00Z"),
        }),
        description: Some("QA notes".into()),
        ..EventChanges::default()
    };
    let updated = update_event(&original, &timed).unwrap();
    assert_eq!(
        updated,
        crlf(&[
            "BEGIN:VCALENDAR",
            "BEGIN:VEVENT",
            "UID:qa-1on1",
            "DTSTART:20261117T080000Z",
            "SUMMARY:QA 1:1",
            "X-QA-AFTER:kept",
            "DTEND:20261117T084500Z",
            "DESCRIPTION:QA notes",
            "END:VEVENT",
            "END:VCALENDAR",
        ])
    );
    let all_day = EventChanges {
        timing: Some(Timing::AllDay {
            first: Date::parse("2026-11-18").unwrap(),
            last: Date::parse("2026-11-18").unwrap(),
        }),
        ..EventChanges::default()
    };
    let updated = update_event(&updated, &all_day).unwrap();
    assert!(updated.contains("\r\nDTSTART;VALUE=DATE:20261118\r\n"));
    assert!(updated.contains("\r\nDTEND;VALUE=DATE:20261119\r\n"));
    assert!(!updated.contains("TZID"));
}

#[test]
fn update_refuses_what_is_not_one_event() {
    let changes = EventChanges {
        summary: Some("QA".into()),
        ..EventChanges::default()
    };
    assert_eq!(
        update_event(&crlf(TODO), &changes).unwrap_err().message,
        "This is not an event."
    );
    let two = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-a",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:qa-b",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    assert_eq!(
        update_event(&two, &changes).unwrap_err().message,
        "This object holds more than one event; nothing was changed."
    );
    assert_eq!(
        update_event("BEGIN:VCARD\r\nFN:QA\r\nEND:VCARD\r\n", &changes)
            .unwrap_err()
            .message,
        "This is not a calendar object."
    );
    assert!(update_event("not an object", &changes).is_err());
}

#[test]
fn completing_a_todo_sets_three_fields_and_keeps_the_rest() {
    let done = complete_todo(&crlf(TODO), utc("2026-11-19T15:04:05Z")).unwrap();
    assert_eq!(
        done,
        crlf(&[
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//QA//fixture//EN",
            "BEGIN:VTODO",
            "UID:qa-follow-up",
            "DTSTAMP:20261101T080000Z",
            "SUMMARY:QA follow-up",
            "DUE;VALUE=DATE:20261120",
            "STATUS:COMPLETED",
            "PERCENT-COMPLETE:100",
            "X-QA-ORDER:3",
            "COMPLETED:20261119T150405Z",
            "END:VTODO",
            "END:VCALENDAR",
        ])
    );
    let todos = todos_of(&done).unwrap();
    assert!(todos[0].done());
    assert_eq!(todos[0].percent, Some(100));
    assert_eq!(
        todos[0].completed.as_ref().unwrap().shown,
        "2026-11-19T15:04:05Z"
    );
    assert_eq!(
        complete_todo(&crlf(STANDUP), utc("2026-11-19T15:04:05Z"))
            .unwrap_err()
            .message,
        "This is not a to-do."
    );
}

#[test]
fn todos_read_open_and_done() {
    let todos = todos_of(&crlf(TODO)).unwrap();
    assert_eq!(todos.len(), 1);
    let t = &todos[0];
    assert_eq!(t.summary.as_deref(), Some("QA follow-up"));
    assert_eq!(t.due.as_ref().unwrap().shown, "2026-11-20");
    assert!(t.due.as_ref().unwrap().date_only);
    assert_eq!(t.percent, Some(40));
    assert!(!t.done());
}

#[test]
fn vcards_3_and_4_read() {
    let three = crlf(&[
        "BEGIN:VCARD",
        "VERSION:3.0",
        "FN:QA Person One",
        "N:One;QA;;;",
        "EMAIL;TYPE=INTERNET:qa-user@example.test",
        "TEL;TYPE=CELL:+1 555 0100",
        "ORG:QA Org\\, Ltd;Testing",
        "END:VCARD",
    ]);
    let c = contact_of(&three).unwrap();
    assert_eq!(c.name.as_deref(), Some("QA Person One"));
    assert_eq!(c.emails, ["qa-user@example.test"]);
    assert_eq!(c.phones, ["+1 555 0100"]);
    assert_eq!(c.org.as_deref(), Some("QA Org, Ltd, Testing"));

    let four = crlf(&[
        "BEGIN:VCARD",
        "VERSION:4.0",
        "N:Two;QA;;Dr.;",
        "EMAIL;TYPE=work:qa-two@example.test",
        "TEL;VALUE=uri;TYPE=voice:tel:+1-555-0101",
        "item1.EMAIL:mailto:qa-two-alt@example.test",
        "X-QA-NOTE:kept",
        "END:VCARD",
    ]);
    let c = contact_of(&four).unwrap();
    assert_eq!(c.name.as_deref(), Some("Dr. QA Two"));
    assert_eq!(c.emails, ["qa-two@example.test", "qa-two-alt@example.test"]);
    assert_eq!(c.phones, ["+1-555-0101"]);
    assert_eq!(c.org, None);
    // The writer serves vCard too: read and written back, every line is kept.
    assert_eq!(ical::write_all(&ical::parse(&four).unwrap()), four);

    let many: Vec<String> = (0..9)
        .map(|i| format!("EMAIL:qa-{i}@example.test"))
        .collect();
    let mut lines = vec!["BEGIN:VCARD".to_owned(), "FN:QA Many".to_owned()];
    lines.extend(many);
    lines.push("END:VCARD".to_owned());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    assert_eq!(
        contact_of(&crlf(&refs)).unwrap().emails.len(),
        calendar_tools::objects::MAX_CONTACT_VALUES
    );
    assert!(contact_of(&crlf(STANDUP)).is_err());
}

#[test]
fn the_time_of_a_repeating_event_is_not_changed() {
    let timing = Some(Timing::Timed {
        start: utc("2026-11-17T08:00:00Z"),
        end: utc("2026-11-17T08:45:00Z"),
    });
    let move_it = EventChanges {
        timing,
        ..EventChanges::default()
    };
    // An RRULE on the master.
    assert_eq!(
        update_event(&crlf(STANDUP), &move_it).unwrap_err().message,
        REPEATING_EVENT_TIME
    );
    assert_eq!(
        REPEATING_EVENT_TIME,
        "This event repeats; its time can't be changed here. Nothing was changed."
    );
    // An all-day move and a move with other fields are refused the same way.
    let all_day = EventChanges {
        summary: Some("QA standup v2".into()),
        timing: Some(Timing::AllDay {
            first: Date::parse("2026-11-18").unwrap(),
            last: Date::parse("2026-11-18").unwrap(),
        }),
        ..EventChanges::default()
    };
    assert_eq!(
        update_event(&crlf(STANDUP), &all_day).unwrap_err().message,
        REPEATING_EVENT_TIME
    );
    // An RDATE, or only an override of one occurrence, also counts.
    let rdate = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-rdate",
        "DTSTART:20261116T090000Z",
        "RDATE:20261120T090000Z",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    assert_eq!(
        update_event(&rdate, &move_it).unwrap_err().message,
        REPEATING_EVENT_TIME
    );
    let overridden = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-over",
        "DTSTART:20261116T090000Z",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:qa-over",
        "RECURRENCE-ID:20261116T090000Z",
        "DTSTART:20261116T100000Z",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    assert_eq!(
        update_event(&overridden, &move_it).unwrap_err().message,
        REPEATING_EVENT_TIME
    );
    // The summary of a repeating event still changes.
    let rename = EventChanges {
        summary: Some("QA standup v2".into()),
        ..EventChanges::default()
    };
    let renamed = update_event(&crlf(STANDUP), &rename).unwrap();
    assert!(renamed.contains("\r\nSUMMARY:QA standup v2\r\n"));
    assert!(renamed.contains("\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\n"));
}

#[test]
fn a_repeating_todo_is_not_completed() {
    let repeating: Vec<&str> = TODO
        .iter()
        .flat_map(|l| {
            std::iter::once(*l).chain((*l == "STATUS:NEEDS-ACTION").then_some("RRULE:FREQ=WEEKLY"))
        })
        .collect();
    assert_eq!(
        complete_todo(&crlf(&repeating), utc("2026-11-19T15:04:05Z"))
            .unwrap_err()
            .message,
        REPEATING_TODO
    );
    assert!(REPEATING_TODO.starts_with("This to-do repeats; "));
    assert!(complete_todo(&crlf(TODO), utc("2026-11-19T15:04:05Z")).is_ok());
}

#[test]
fn only_an_event_passes_the_delete_check() {
    let plain = crlf(&[
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "BEGIN:VEVENT",
        "UID:qa-plain",
        "DTSTART:20261116T090000Z",
        "SUMMARY:QA plain",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    assert!(check_event_for_delete(&plain).is_ok());
    // A time zone, an alarm and overrides of its own occurrences are part of the event.
    assert!(check_event_for_delete(&crlf(STANDUP)).is_ok());

    let not_event = "This is not an event; nothing was deleted.";
    let card = crlf(&["BEGIN:VCARD", "VERSION:4.0", "FN:QA Person", "END:VCARD"]);
    let mixed = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-plain",
        "END:VEVENT",
        "BEGIN:VTODO",
        "UID:qa-todo",
        "END:VTODO",
        "END:VCALENDAR",
    ]);
    let other_uid_override = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-plain",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:qa-other",
        "RECURRENCE-ID:20261116T090000Z",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    let two_tops = format!("{plain}{plain}");
    for body in [
        crlf(TODO),
        card,
        mixed,
        other_uid_override,
        two_tops,
        "not an object".to_owned(),
    ] {
        assert_eq!(
            check_event_for_delete(&body).unwrap_err().message,
            not_event,
            "{body}"
        );
    }
    let two = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-a",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:qa-b",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    assert_eq!(
        check_event_for_delete(&two).unwrap_err().message,
        "This object holds more than one event; nothing was deleted."
    );
}
