#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
//! The `calendar` box: tool table, manifest line and strict argument parsing (QA names only).

use calendar_tools::time::{Date, Utc};
use calendar_tools::{
    manifest_line, parse, Call, Moment, Timing, BOX_ID, COMPLETE_TODO, CONTACTS_SEARCH,
    CREATE_EVENT, CREATE_TODO, DELETE_EVENT, EVENTS, GET, LIST, MAX_ARGUMENTS_TEXT,
    MAX_DESCRIPTION_BYTES, SERVER, TODOS, TOOLS, UPDATE_EVENT,
};
use js_json::JValue;

fn refused(tool: &str, arguments: &str) -> String {
    match parse(tool, arguments) {
        Ok(call) => panic!("{tool} {arguments} parsed as {call:?}"),
        Err(error) => error.message,
    }
}

fn utc(text: &str) -> Utc {
    Utc::parse_rfc3339(text).unwrap()
}

fn date(text: &str) -> Date {
    Date::parse(text).unwrap()
}

#[test]
fn tool_table_names_and_write_flags() {
    let table: Vec<(&str, bool)> = TOOLS.iter().map(|t| (t.name, t.write)).collect();
    assert_eq!(
        table,
        [
            ("calendar_list", false),
            ("calendar_events", false),
            ("calendar_todos", false),
            ("calendar_get", false),
            ("contacts_search", false),
            ("calendar_create_event", true),
            ("calendar_update_event", true),
            ("calendar_delete_event", true),
            ("calendar_create_todo", true),
            ("calendar_complete_todo", true),
        ]
    );
    assert_eq!(BOX_ID, "calendar");
    assert_eq!(SERVER, "noevia");
}

#[test]
fn schemas_are_closed_objects_whose_keys_parse_accepts() {
    for tool in TOOLS {
        let schema = js_json::parse(tool.input_schema).unwrap();
        assert_eq!(schema.get("type").as_str(), Some("object"), "{}", tool.name);
        assert_eq!(
            schema.get("additionalProperties").as_bool(),
            Some(false),
            "{}",
            tool.name
        );
        let JValue::Obj(properties) = schema.get("properties") else {
            panic!("{} has no properties", tool.name);
        };
        let keys: Vec<&str> = properties.iter().map(|(k, _)| k.as_str()).collect();
        if let JValue::Arr(required) = schema.get("required") {
            for key in required {
                assert!(keys.contains(&key.as_str().unwrap()), "{}", tool.name);
            }
        }
        // Every schema key is one parse knows (a refusal, if any, is about the value).
        for key in &keys {
            let message = parse(tool.name, &format!("{{\"{key}\":7}}"))
                .err()
                .map(|e| e.message)
                .unwrap_or_default();
            assert!(
                !message.starts_with("Unknown argument"),
                "{} {key}: {message}",
                tool.name
            );
        }
        assert!(tool.description.len() < 200, "{}", tool.name);
    }
}

#[test]
fn manifest_line_lists_every_tool_and_the_reads() {
    let line = js_json::parse(&manifest_line()).unwrap();
    assert_eq!(line.get("id").as_str(), Some("calendar"));
    assert_eq!(line.get("server").as_str(), Some("noevia"));
    let names = |key: &str| -> Vec<String> {
        match line.get(key) {
            JValue::Arr(items) => items
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect(),
            _ => panic!("{key}"),
        }
    };
    assert_eq!(names("tools").len(), 10);
    assert_eq!(
        names("reads"),
        [
            "calendar_list",
            "calendar_events",
            "calendar_todos",
            "calendar_get",
            "contacts_search"
        ]
    );
}

#[test]
fn every_call_is_write_exactly_when_its_tool_is() {
    let samples = [
        (LIST, "{}"),
        (EVENTS, r#"{"start":"2026-11-16","end":"2026-11-17"}"#),
        (TODOS, "{}"),
        (GET, r#"{"href":"personal/qa-standup.ics"}"#),
        (CONTACTS_SEARCH, r#"{"query":"qa"}"#),
        (
            CREATE_EVENT,
            r#"{"calendar":"personal/","summary":"QA standup","date":"2026-11-16"}"#,
        ),
        (
            UPDATE_EVENT,
            r#"{"href":"personal/qa-standup.ics","summary":"QA standup"}"#,
        ),
        (DELETE_EVENT, r#"{"href":"personal/qa-standup.ics"}"#),
        (
            CREATE_TODO,
            r#"{"calendar":"personal/","summary":"QA follow-up"}"#,
        ),
        (COMPLETE_TODO, r#"{"href":"personal/qa-follow-up.ics"}"#),
    ];
    for (tool, arguments) in samples {
        let call = parse(tool, arguments).unwrap();
        let write = TOOLS.iter().find(|t| t.name == tool).unwrap().write;
        assert_eq!(call.is_write(), write, "{tool}");
    }
}

#[test]
fn reads_parse() {
    assert_eq!(parse(LIST, "").unwrap(), Call::List);
    assert_eq!(parse(LIST, "  {} ").unwrap(), Call::List);
    assert_eq!(
        parse(TODOS, "").unwrap(),
        Call::Todos {
            include_done: false
        }
    );
    assert_eq!(
        parse(TODOS, r#"{"include_done":true}"#).unwrap(),
        Call::Todos { include_done: true }
    );
    assert_eq!(
        parse(TODOS, r#"{"include_done":null}"#).unwrap(),
        Call::Todos {
            include_done: false
        }
    );
    assert_eq!(
        parse(GET, r#"{"href":" personal/qa%40standup.ics "}"#).unwrap(),
        Call::Get {
            href: "personal/qa%40standup.ics".into()
        }
    );
    assert_eq!(
        parse(CONTACTS_SEARCH, r#"{"query":"  qa-user@example.test "}"#).unwrap(),
        Call::ContactsSearch {
            query: "qa-user@example.test".into()
        }
    );
}

#[test]
fn events_take_dates_and_zoned_times_as_a_utc_range() {
    let Call::Events { range, calendar } = parse(
        EVENTS,
        r#"{"start":"2026-11-16T00:00:00+01:00","end":"2026-11-23","calendar":"personal"}"#,
    )
    .unwrap() else {
        panic!("not events");
    };
    assert_eq!(range.start.ical(), "20261115T230000Z");
    assert_eq!(range.end.ical(), "20261123T000000Z");
    assert_eq!(calendar.as_deref(), Some("personal/"));

    let Call::Events { range, calendar } = parse(
        EVENTS,
        r#"{"start":"2026-11-16t09:00:00.123z","end":"2026-11-16T17:30:00-05:00","calendar":""}"#,
    )
    .unwrap() else {
        panic!("not events");
    };
    assert_eq!(range.start.ical(), "20261116T090000Z");
    assert_eq!(range.end.ical(), "20261116T223000Z");
    assert_eq!(calendar, None);
}

#[test]
fn events_range_bounds() {
    // Exactly 31 days is the widest range.
    assert!(parse(EVENTS, r#"{"start":"2026-11-01","end":"2026-12-02"}"#).is_ok());
    assert_eq!(
        refused(
            EVENTS,
            r#"{"start":"2026-11-01T00:00:00Z","end":"2026-12-02T00:00:01Z"}"#
        ),
        "The range can be at most 31 days."
    );
    assert_eq!(
        refused(EVENTS, r#"{"start":"2026-11-16","end":"2026-11-16"}"#),
        "end must be after start."
    );
    assert_eq!(
        refused(
            EVENTS,
            r#"{"start":"2026-11-16T10:00:00+01:00","end":"2026-11-16T09:00:00Z"}"#
        ),
        "end must be after start."
    );
    assert_eq!(
        refused(EVENTS, r#"{"start":"2026-11-16"}"#),
        "end is required."
    );
    assert_eq!(
        refused(EVENTS, r#"{"end":"2026-11-16"}"#),
        "start is required."
    );
}

#[test]
fn bad_dates_are_refused() {
    let help = "start must be a date (YYYY-MM-DD) or an RFC 3339 time with a zone, e.g. 2026-11-16T09:00:00Z.";
    for bad in [
        "2026-02-29",
        "2026-13-01",
        "2026-11-31",
        "0000-01-01",
        "16/11/2026",
        "2026-11-16T09:00:00",
        "2026-11-16T09:00Z",
        "2026-11-16T24:00:00Z",
        "2026-11-16T09:60:00Z",
        "2026-11-16T09:00:00+24:00",
        "2026-11-16T09:00:00+0100",
        "2026-11-16T09:00:00.Z",
        "2026-11-16 09:00:00Z",
        "+2026-11-16",
        "tomorrow",
        "",
    ] {
        let arguments = format!(r#"{{"start":"{bad}","end":"2026-11-20"}}"#);
        assert_eq!(refused(EVENTS, &arguments), help, "{bad}");
    }
    // A leap day and a leap second.
    assert!(parse(EVENTS, r#"{"start":"2024-02-29","end":"2024-03-01"}"#).is_ok());
    assert!(parse(
        EVENTS,
        r#"{"start":"2016-12-31T23:59:60Z","end":"2017-01-01"}"#
    )
    .is_ok());
    // A zone that moves the time out of year 9999.
    assert!(parse(
        EVENTS,
        r#"{"start":"9999-12-31T23:00:00-02:00","end":"9999-12-31T23:30:00Z"}"#
    )
    .is_err());
}

#[test]
fn unknown_tools_keys_types_and_json_are_refused() {
    assert_eq!(refused("calendar_nope", "{}"), "Unknown calendar tool.");
    assert_eq!(refused("nc_calendar_list", "{}"), "Unknown calendar tool.");
    assert_eq!(
        refused(LIST, r#"{"calendar":"personal/"}"#),
        "This tool takes no arguments."
    );
    assert_eq!(
        refused(
            EVENTS,
            r#"{"start":"2026-11-16","end":"2026-11-17","limit":5}"#
        ),
        "Unknown argument; this tool takes: start, end, calendar."
    );
    assert_eq!(
        refused(TODOS, r#"{"include_done":"yes"}"#),
        "include_done must be true or false."
    );
    assert_eq!(refused(GET, r#"{"href":7}"#), "href must be a string.");
    assert_eq!(
        refused(EVENTS, r#"{"start":["2026-11-16"],"end":"2026-11-17"}"#),
        "start must be a string."
    );
    for bad in ["[1]", "\"x\"", "{", "null", "7"] {
        assert_eq!(
            refused(LIST, bad),
            "The arguments must be a JSON object.",
            "{bad}"
        );
    }
    let huge = format!(r#"{{"query":"{}"}}"#, "q".repeat(MAX_ARGUMENTS_TEXT));
    assert_eq!(
        refused(CONTACTS_SEARCH, &huge),
        "The arguments are too long."
    );
}

#[test]
fn over_long_strings_are_refused() {
    let long = "q".repeat(501);
    assert_eq!(
        refused(
            CREATE_TODO,
            &format!(r#"{{"calendar":"personal/","summary":"{long}"}}"#)
        ),
        "summary is too long (at most 500 bytes)."
    );
    assert_eq!(
        refused(GET, &format!(r#"{{"href":"personal/{long}.ics"}}"#)),
        "href is too long (at most 500 bytes)."
    );
    let description = "d".repeat(MAX_DESCRIPTION_BYTES + 1);
    assert_eq!(
        refused(
            UPDATE_EVENT,
            &format!(r#"{{"href":"personal/qa.ics","description":"{description}"}}"#)
        ),
        "description is too long (at most 8192 bytes)."
    );
    let ok = "d".repeat(MAX_DESCRIPTION_BYTES);
    assert!(parse(
        UPDATE_EVENT,
        &format!(r#"{{"href":"personal/qa.ics","description":"{ok}"}}"#)
    )
    .is_ok());
}

#[test]
fn contacts_query_bounds() {
    let help = "query must be 1 to 100 characters.";
    assert_eq!(refused(CONTACTS_SEARCH, r#"{"query":""}"#), help);
    assert_eq!(refused(CONTACTS_SEARCH, r#"{"query":"   "}"#), help);
    assert_eq!(refused(CONTACTS_SEARCH, "{}"), help);
    let long = "é".repeat(101);
    assert_eq!(
        refused(CONTACTS_SEARCH, &format!(r#"{{"query":"{long}"}}"#)),
        help
    );
    // 100 two-byte characters are 100 characters.
    let ok = "é".repeat(100);
    assert!(parse(CONTACTS_SEARCH, &format!(r#"{{"query":"{ok}"}}"#)).is_ok());
    assert_eq!(
        refused(CONTACTS_SEARCH, r#"{"query":"qa\nuser"}"#),
        "query must be one line."
    );
}

#[test]
fn calendar_hrefs_are_relative_single_segments() {
    for (raw, canonical) in [
        ("personal", "personal/"),
        ("personal/", "personal/"),
        ("def-calendar/", "def-calendar/"),
        ("qa%20team/", "qa%20team/"),
        ("qa%40example.test/", "qa%40example.test/"),
    ] {
        let Call::CreateTodo { calendar, .. } = parse(
            CREATE_TODO,
            &format!(r#"{{"calendar":"{raw}","summary":"QA follow-up"}}"#),
        )
        .unwrap() else {
            panic!("not a to-do");
        };
        assert_eq!(calendar, canonical, "{raw}");
    }
    let help = "calendar must be a calendar href from calendar_list, e.g. \"personal/\".";
    for bad in [
        "/remote.php/dav/calendars/qa-user/personal/",
        "https://qa-calendar.invalid/caldav/qa/def-calendar/",
        "mailto:qa-user@example.test",
        "../personal/",
        "..",
        ".",
        "%2e%2e/",
        "%2E/",
        "qa%2Fteam/",
        "qa%5Cteam/",
        "qa%zz/",
        "qa%4/",
        "qa%00/",
        "qa%C3/",
        "personal/qa-standup.ics",
        "personal//",
        "qa team/",
        "qa\\team/",
        "personal/?x",
        "personal#x",
        "%20personal/",
    ] {
        let arguments = format!(
            r#"{{"calendar":{},"summary":"QA follow-up"}}"#,
            js_json::stringify(&JValue::from(bad)).unwrap()
        );
        assert_eq!(refused(CREATE_TODO, &arguments), help, "{bad}");
    }
    assert_eq!(
        refused(CREATE_TODO, r#"{"summary":"QA follow-up"}"#),
        "calendar is required."
    );
}

#[test]
fn object_hrefs_are_relative_and_inside_a_calendar() {
    for ok in [
        "personal/qa-standup.ics",
        "def-calendar/qa%20standup.ics",
        "personal/qa-standup@example.test.ics",
        "personal/qa:standup.ics",
        "contacts/qa-one.vcf",
    ] {
        assert_eq!(
            parse(DELETE_EVENT, &format!(r#"{{"href":"{ok}"}}"#)).unwrap(),
            Call::DeleteEvent { href: ok.into() }
        );
    }
    let help =
        "href must be an href from the calendar tools' answers, e.g. \"personal/qa-standup.ics\".";
    for bad in [
        "personal/",
        "qa-standup.ics",
        "/personal/qa-standup.ics",
        "/remote.php/dav/calendars/qa-user/personal/qa-standup.ics",
        "https://qa-calendar.invalid/caldav/qa/def-calendar/qa.ics",
        "personal/../qa.ics",
        "personal/%2E%2E/qa.ics",
        "personal/./qa.ics",
        "personal//qa.ics",
        "personal/qa%2Fx.ics",
        "personal/qa%2fx.ics",
        "personal/qa.ics?x=1",
        "personal/qa.ics#top",
        "personal/qa standup.ics",
        "personal/qa%00.ics",
        "personal/qa%0A.ics",
        "personal/qa%FF.ics",
        "personal/qa%.ics",
        "personal\\qa.ics",
        "a/b/c/d/e/f/g/h/i.ics",
    ] {
        let arguments = format!(
            r#"{{"href":{}}}"#,
            js_json::stringify(&JValue::from(bad)).unwrap()
        );
        assert_eq!(refused(COMPLETE_TODO, &arguments), help, "{bad}");
    }
    assert_eq!(refused(GET, "{}"), "href is required.");
    assert_eq!(refused(GET, r#"{"href":"  "}"#), "href is required.");
}

#[test]
fn create_event_timed_and_all_day() {
    let Call::CreateEvent { calendar, event } = parse(
        CREATE_EVENT,
        r#"{"calendar":"personal/","summary":" QA standup ","start":"2026-11-16T09:00:00+01:00","end":"2026-11-16T09:15:00+01:00","location":"QA room","description":"Line one\nLine two"}"#,
    )
    .unwrap() else {
        panic!("not an event");
    };
    assert_eq!(calendar, "personal/");
    assert_eq!(event.summary, "QA standup");
    assert_eq!(
        event.timing,
        Timing::Timed {
            start: utc("2026-11-16T08:00:00Z"),
            end: utc("2026-11-16T08:15:00Z")
        }
    );
    assert_eq!(event.location.as_deref(), Some("QA room"));
    assert_eq!(event.description.as_deref(), Some("Line one\nLine two"));

    let Call::CreateEvent { event, .. } = parse(
        CREATE_EVENT,
        r#"{"calendar":"personal","summary":"QA offsite","date":"2026-11-18","end_date":"2026-11-19","location":""}"#,
    )
    .unwrap() else {
        panic!("not an event");
    };
    assert_eq!(
        event.timing,
        Timing::AllDay {
            first: date("2026-11-18"),
            last: date("2026-11-19")
        }
    );
    assert_eq!(event.location, None);

    let Call::CreateEvent { event, .. } = parse(
        CREATE_EVENT,
        r#"{"calendar":"personal","summary":"QA day","date":"2026-11-18"}"#,
    )
    .unwrap() else {
        panic!("not an event");
    };
    assert_eq!(
        event.timing,
        Timing::AllDay {
            first: date("2026-11-18"),
            last: date("2026-11-18")
        }
    );
}

#[test]
fn create_event_refusals() {
    let base = r#""calendar":"personal/","summary":"QA standup""#;
    let cases = [
        (
            r#"{"calendar":"personal/","date":"2026-11-18"}"#.to_owned(),
            "summary is required.",
        ),
        (
            r#"{"calendar":"personal/","summary":"  ","date":"2026-11-18"}"#.to_owned(),
            "summary is required.",
        ),
        (
            format!("{{{base}}}"),
            "Give start and end, or date for an all-day event.",
        ),
        (
            format!(r#"{{{base},"start":"2026-11-16T09:00:00Z"}}"#),
            "Give start and end together.",
        ),
        (
            format!(r#"{{{base},"end":"2026-11-16T09:00:00Z"}}"#),
            "Give start and end together.",
        ),
        (
            format!(
                r#"{{{base},"start":"2026-11-16T09:00:00Z","end":"2026-11-16T10:00:00Z","date":"2026-11-16"}}"#
            ),
            "Give start and end, or date (with end_date), not both.",
        ),
        (
            format!(r#"{{{base},"start":"2026-11-16","end":"2026-11-17"}}"#),
            "start must be an RFC 3339 time; use date and end_date for an all-day event.",
        ),
        (
            format!(r#"{{{base},"start":"2026-11-16T10:00:00Z","end":"2026-11-16T10:00:00Z"}}"#),
            "end must be after start.",
        ),
        (
            format!(r#"{{{base},"start":"2026-01-01T00:00:00Z","end":"2027-01-02T00:00:01Z"}}"#),
            "An event can last at most 366 days.",
        ),
        (
            format!(r#"{{{base},"date":"2026-11-18","end_date":"2026-11-17"}}"#),
            "end_date must not be before date.",
        ),
        (
            format!(r#"{{{base},"date":"2026-01-01","end_date":"2027-01-02"}}"#),
            "An event can last at most 366 days.",
        ),
        (
            format!(r#"{{{base},"end_date":"2026-11-18"}}"#),
            "end_date needs date.",
        ),
        (
            format!(r#"{{{base},"date":"2026-11-18T00:00:00Z"}}"#),
            "date must be a date, YYYY-MM-DD.",
        ),
        (
            format!(r#"{{{base},"date":"2026-11-18","location":"QA\nroom"}}"#),
            "location must be one line.",
        ),
        (
            r#"{"calendar":"personal/","summary":"QA\tstandup","date":"2026-11-18"}"#.to_owned(),
            "summary must be one line.",
        ),
        (
            format!(r#"{{{base},"date":"2026-11-18","description":"QA\u0007"}}"#),
            "description must be plain text (line breaks allowed).",
        ),
    ];
    for (arguments, message) in cases {
        assert_eq!(refused(CREATE_EVENT, &arguments), message, "{arguments}");
    }
    // 366 days is the longest event.
    assert!(parse(
        CREATE_EVENT,
        &format!(r#"{{{base},"date":"2026-01-01","end_date":"2027-01-01"}}"#)
    )
    .is_ok());
}

#[test]
fn update_event_changes_only_given_fields() {
    let Call::UpdateEvent { href, changes } = parse(
        UPDATE_EVENT,
        r#"{"href":"personal/qa-standup.ics","location":"","start":"2026-11-16T09:00:00Z","end":"2026-11-16T09:30:00Z"}"#,
    )
    .unwrap() else {
        panic!("not an update");
    };
    assert_eq!(href, "personal/qa-standup.ics");
    assert_eq!(changes.summary, None);
    assert_eq!(changes.location.as_deref(), Some(""));
    assert_eq!(changes.description, None);
    assert_eq!(
        changes.timing,
        Some(Timing::Timed {
            start: utc("2026-11-16T09:00:00Z"),
            end: utc("2026-11-16T09:30:00Z")
        })
    );
    assert_eq!(
        refused(UPDATE_EVENT, r#"{"href":"personal/qa-standup.ics"}"#),
        "Give at least one field to change."
    );
    assert_eq!(
        refused(
            UPDATE_EVENT,
            r#"{"href":"personal/qa-standup.ics","summary":" "}"#
        ),
        "summary cannot be empty."
    );
    assert_eq!(
        refused(UPDATE_EVENT, r#"{"summary":"QA standup"}"#),
        "href is required."
    );
}

#[test]
fn create_todo_due_forms() {
    let Call::CreateTodo { todo, .. } = parse(
        CREATE_TODO,
        r#"{"calendar":"personal/","summary":"QA follow-up","due":"2026-11-20"}"#,
    )
    .unwrap() else {
        panic!("not a to-do");
    };
    assert_eq!(todo.due, Some(Moment::Date(date("2026-11-20"))));
    let Call::CreateTodo { todo, .. } = parse(
        CREATE_TODO,
        r#"{"calendar":"personal/","summary":"QA follow-up","due":"2026-11-20T17:00:00+01:00"}"#,
    )
    .unwrap() else {
        panic!("not a to-do");
    };
    assert_eq!(todo.due, Some(Moment::Time(utc("2026-11-20T16:00:00Z"))));
    assert_eq!(
        refused(
            CREATE_TODO,
            r#"{"calendar":"personal/","summary":"QA follow-up","due":"Friday"}"#
        ),
        "due must be a date (YYYY-MM-DD) or an RFC 3339 time with a zone, e.g. 2026-11-16T09:00:00Z."
    );
}

#[test]
fn time_arithmetic_matches_known_instants() {
    assert_eq!(Utc::from_unix(0).unwrap().iso(), "1970-01-01T00:00:00Z");
    assert_eq!(
        Utc::from_unix(1_000_000_000).unwrap().iso(),
        "2001-09-09T01:46:40Z"
    );
    assert_eq!(
        Utc::from_unix(951_782_400).unwrap().ical(),
        "20000229T000000Z"
    );
    assert_eq!(utc("1969-12-31T23:59:59Z").unix(), -1, "before the epoch");
    assert_eq!(utc("0001-01-01T00:00:00Z").iso(), "0001-01-01T00:00:00Z");
    assert_eq!(utc("9999-12-31T23:59:59Z").ical(), "99991231T235959Z");
    assert!(Utc::from_unix(utc("9999-12-31T23:59:59Z").unix() + 1).is_none());
    assert_eq!(date("2026-12-31").following().unwrap().iso(), "2027-01-01");
    assert_eq!(date("2028-02-28").following().unwrap().iso(), "2028-02-29");
    assert!(date("9999-12-31").following().is_none());
    assert_eq!(date("2026-11-16").days_until(date("2026-12-17")), 31);
    assert_eq!(date("2026-11-16").ical(), "20261116");
    assert_eq!(date("1900-03-01").start().iso(), "1900-03-01T00:00:00Z");
    assert!(Date::parse("1900-02-29").is_none());
    assert!(Date::parse("2000-02-29").is_some());
}
