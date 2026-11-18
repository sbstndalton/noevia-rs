#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
//! Request bodies, the multistatus reader and the model-facing summaries, over synthetic answers
//! in both path shapes: today's server (`/remote.php/dav/calendars/qa-user/…`) and the proxied
//! calendar server (`/caldav/<principal uuid>/def-calendar/…`). QA names only.

use calendar_tools::dav::{
    addressbook_query, calendar_query_events, calendar_query_todos, escape, propfind_calendar_home,
    read_multistatus, Multistatus, CONTACTS_QUERY_LIMIT, MAX_MULTISTATUS_BYTES, MAX_RESOURCES,
    NS_CALDAV, NS_CALENDARSERVER, NS_CARDDAV, NS_DAV,
};
use calendar_tools::href::{request_path, Home};
use calendar_tools::summary::{
    calendars_answer, contacts_answer, events_answer, object_answer, todos_answer, MAX_CONTACTS,
    MAX_DESCRIPTION_CHARS, MAX_EVENTS,
};
use calendar_tools::{parse, Call, EVENTS};
use js_json::JValue;

const HOME_A: &str = "/remote.php/dav/calendars/qa-user/";
const PRINCIPAL: &str = "1284d238-aa92-42ce-bdc4-0b0000009157";

fn home_b() -> String {
    format!("https://qa-calendar.invalid/caldav/{PRINCIPAL}/")
}

fn json(text: &str) -> JValue {
    js_json::parse(text).unwrap()
}

fn arr(value: &JValue) -> &[JValue] {
    match value {
        JValue::Arr(items) => items.as_slice(),
        other => panic!("not an array: {other:?}"),
    }
}

fn crlf(lines: &[&str]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

fn read(body: &str, home: &str) -> Multistatus {
    read_multistatus(body, home).unwrap()
}

// --- request bodies -------------------------------------------------------------------------

fn element_names(xml: &str) -> Vec<(String, String)> {
    let doc = roxmltree::Document::parse(xml).unwrap();
    doc.descendants()
        .filter(roxmltree::Node::is_element)
        .map(|n| {
            (
                n.tag_name().namespace().unwrap_or_default().to_owned(),
                n.tag_name().name().to_owned(),
            )
        })
        .collect()
}

fn has(names: &[(String, String)], namespace: &str, name: &str) -> bool {
    names.iter().any(|(ns, n)| ns == namespace && n == name)
}

#[test]
fn propfind_asks_for_the_collection_properties() {
    let body = propfind_calendar_home();
    let names = element_names(&body);
    assert_eq!(names[0], (NS_DAV.to_owned(), "propfind".to_owned()));
    for (ns, name) in [
        (NS_DAV, "resourcetype"),
        (NS_DAV, "displayname"),
        (NS_CALDAV, "supported-calendar-component-set"),
        (NS_CALENDARSERVER, "getctag"),
        (NS_DAV, "getetag"),
    ] {
        assert!(has(&names, ns, name), "{name}");
    }
}

#[test]
fn event_query_has_a_utc_time_range() {
    let Call::Events { range, .. } = parse(
        EVENTS,
        r#"{"start":"2026-11-16T00:00:00+01:00","end":"2026-11-23T00:00:00+01:00"}"#,
    )
    .unwrap() else {
        panic!("not events");
    };
    let body = calendar_query_events(&range);
    let doc = roxmltree::Document::parse(&body).unwrap();
    let root = doc.root_element();
    assert_eq!(root.tag_name().namespace(), Some(NS_CALDAV));
    assert_eq!(root.tag_name().name(), "calendar-query");
    let comps: Vec<&str> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "comp-filter")
        .filter_map(|n| n.attribute("name"))
        .collect();
    assert_eq!(comps, ["VCALENDAR", "VEVENT"]);
    let range_node = doc
        .descendants()
        .find(|n| n.tag_name().name() == "time-range")
        .unwrap();
    assert_eq!(range_node.tag_name().namespace(), Some(NS_CALDAV));
    assert_eq!(range_node.attribute("start"), Some("20261115T230000Z"));
    assert_eq!(range_node.attribute("end"), Some("20261122T230000Z"));
    let names = element_names(&body);
    assert!(has(&names, NS_DAV, "getetag"));
    assert!(has(&names, NS_CALDAV, "calendar-data"));
}

#[test]
fn todo_query_skips_completed_unless_asked() {
    let open = calendar_query_todos(false);
    let names = element_names(&open);
    assert!(has(&names, NS_CALDAV, "is-not-defined"));
    let doc = roxmltree::Document::parse(&open).unwrap();
    let filter = doc
        .descendants()
        .find(|n| n.tag_name().name() == "prop-filter")
        .unwrap();
    assert_eq!(filter.attribute("name"), Some("COMPLETED"));
    assert_eq!(
        filter.parent_element().unwrap().attribute("name"),
        Some("VTODO")
    );

    let all = calendar_query_todos(true);
    let names = element_names(&all);
    assert!(!has(&names, NS_CALDAV, "is-not-defined"));
    assert!(has(&names, NS_CALDAV, "comp-filter"));
    assert!(has(&names, NS_CALDAV, "calendar-data"));
}

#[test]
fn addressbook_query_matches_fn_or_email_and_escapes_the_query() {
    let query = "QA <one> & \"two\" 'x'";
    let body = addressbook_query(query);
    assert!(body.contains("QA &lt;one&gt; &amp; &quot;two&quot; &apos;x&apos;"));
    let doc = roxmltree::Document::parse(&body).unwrap();
    let root = doc.root_element();
    assert_eq!(root.tag_name().namespace(), Some(NS_CARDDAV));
    assert_eq!(root.tag_name().name(), "addressbook-query");
    let filter = doc
        .descendants()
        .find(|n| n.tag_name().name() == "filter")
        .unwrap();
    assert_eq!(filter.attribute("test"), Some("anyof"));
    let props: Vec<&str> = filter
        .children()
        .filter(roxmltree::Node::is_element)
        .filter_map(|n| n.attribute("name"))
        .collect();
    assert_eq!(props, ["FN", "EMAIL"]);
    let matches: Vec<&str> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "text-match")
        .map(|n| {
            assert_eq!(n.attribute("match-type"), Some("contains"));
            n.text().unwrap()
        })
        .collect();
    assert_eq!(matches, [query, query]);
    let limit = doc
        .descendants()
        .find(|n| n.tag_name().name() == "nresults")
        .unwrap();
    assert_eq!(limit.tag_name().namespace(), Some(NS_CARDDAV));
    // One more than an answer lists, so a cut list shows.
    assert_eq!(CONTACTS_QUERY_LIMIT, MAX_CONTACTS + 1);
    assert_eq!(limit.text(), Some("26"));
    let names = element_names(&body);
    assert!(has(&names, NS_CARDDAV, "address-data"));
    assert!(has(&names, NS_DAV, "getetag"));
}

#[test]
fn xml_escape_drops_what_xml_cannot_carry() {
    assert_eq!(escape("a&b<c>d\"e'f"), "a&amp;b&lt;c&gt;d&quot;e&apos;f");
    assert_eq!(escape("qa\u{0}\u{1}\u{FFFF}\tx\n"), "qa\tx\n");
    // Escaped text always parses back to itself.
    let text = "QA ]]> <![CDATA[ & &amp; é 😀";
    let xml = format!("<x>{}</x>", escape(text));
    let doc = roxmltree::Document::parse(&xml).unwrap();
    assert_eq!(doc.root_element().text(), Some(text));
}

// --- multistatus: calendar homes -------------------------------------------------------------

/// A Depth 1 PROPFIND answer from today's server.
const PROPFIND_A: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/">
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:displayname/><cs:getctag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/personal/</d:href>
  <d:propstat>
   <d:prop>
    <d:resourcetype><d:collection/><cal:calendar/></d:resourcetype>
    <d:displayname>QA Personal</d:displayname>
    <cal:supported-calendar-component-set><cal:comp name="VEVENT"/><cal:comp name="VTODO"/></cal:supported-calendar-component-set>
    <cs:getctag>qa-ctag-7</cs:getctag>
   </d:prop>
   <d:status>HTTP/1.1 200 OK</d:status>
  </d:propstat>
  <d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/inbox/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/><cal:schedule-inbox/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/qa%20team</d:href>
  <d:propstat>
   <d:prop>
    <d:resourcetype><d:collection/><cal:calendar/></d:resourcetype>
    <d:displayname>QA &amp; Team</d:displayname>
   </d:prop>
   <d:status>HTTP/1.1 200 OK</d:status>
  </d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/hidden/</d:href>
  <d:propstat>
   <d:prop><d:resourcetype><d:collection/><cal:calendar/></d:resourcetype><d:displayname>QA not found</d:displayname></d:prop>
   <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-other/personal/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/><cal:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/calendars/qa-user/%2e%2e/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/><cal:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
</d:multistatus>"#;

/// The same kind of answer from the proxied calendar server: default namespace, other prefixes,
/// one absolute-URL href, a UUID principal.
fn propfind_b() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<multistatus xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/" xmlns:CR="urn:ietf:params:xml:ns:carddav">
<response><href>/caldav/{PRINCIPAL}/</href><propstat><prop><resourcetype><collection/><principal/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat></response>
<response><href>/caldav/{PRINCIPAL}/def-calendar/</href><propstat><prop><resourcetype><C:calendar/><collection/></resourcetype><displayname>QA Default</displayname><C:supported-calendar-component-set><C:comp name="VEVENT"/><C:comp name="VJOURNAL"/><C:comp name="VTODO"/></C:supported-calendar-component-set><CS:getctag>"qa-ctag-1"</CS:getctag><getetag>"qa-etag-1"</getetag></prop><status>HTTP/1.1 200 OK</status></propstat></response>
<response><href>https://qa-calendar.invalid/caldav/{PRINCIPAL}/qa-work/</href><propstat><prop><resourcetype><collection/><C:calendar/></resourcetype><displayname>QA Work</displayname></prop><status>HTTP/1.1 200 OK</status></propstat></response>
<response><href>/caldav/{PRINCIPAL}/def-addressbook/</href><propstat><prop><resourcetype><collection/><CR:addressbook/></resourcetype><displayname>QA Contacts</displayname></prop><status>HTTP/1.1 200 OK</status></propstat></response>
</multistatus>"#
    )
}

#[test]
fn calendar_home_today_s_server() {
    let ms = read(PROPFIND_A, HOME_A);
    assert!(ms.complete);
    let hrefs: Vec<&str> = ms.resources.iter().map(|r| r.href.as_str()).collect();
    // The home itself, another user's calendar and a dot-dot href are not listed.
    assert_eq!(hrefs, ["personal/", "inbox/", "qa%20team/", "hidden/"]);
    let personal = &ms.resources[0];
    assert!(personal.calendar && personal.collection && !personal.addressbook);
    assert_eq!(personal.display_name.as_deref(), Some("QA Personal"));
    assert_eq!(personal.components, ["VEVENT", "VTODO"]);
    assert_eq!(personal.ctag.as_deref(), Some("qa-ctag-7"));
    assert_eq!(personal.etag, None);
    // Another user's calendar is counted as outside; the dot-dot href is under the home.
    assert_eq!(ms.outside, 1);
    assert!(!ms.truncated);
    // A 404 propstat gives nothing.
    assert!(!ms.resources[3].calendar);
    assert_eq!(ms.resources[3].display_name, None);

    let answer = json(&calendars_answer(&ms.resources));
    let calendars = arr(answer.get("calendars"));
    assert_eq!(calendars.len(), 2);
    assert_eq!(calendars[0].get("href").as_str(), Some("personal/"));
    assert_eq!(calendars[0].get("name").as_str(), Some("QA Personal"));
    assert_eq!(arr(calendars[0].get("components")).len(), 2);
    assert_eq!(calendars[1].get("href").as_str(), Some("qa%20team/"));
    assert_eq!(calendars[1].get("name").as_str(), Some("QA & Team"));
    assert!(calendars[1].get("components").is_nullish());
    assert_eq!(answer.get("complete").as_bool(), Some(true));
    // No ctag, etag or address in what the model sees.
    let text = calendars_answer(&ms.resources);
    assert!(!text.contains("ctag") && !text.contains("remote.php"));

    // Every listed href is one the tools take back.
    for c in calendars {
        let href = c.get("href").as_str().unwrap();
        let arguments = format!(r#"{{"calendar":"{href}","summary":"QA","date":"2026-11-16"}}"#);
        assert!(
            parse(calendar_tools::CREATE_EVENT, &arguments).is_ok(),
            "{href}"
        );
    }
}

#[test]
fn calendar_home_proxied_calendar_server() {
    let body = propfind_b();
    // The home given as a URL or as a path reads the same.
    let by_path = read(&body, &format!("/caldav/{PRINCIPAL}"));
    let ms = read(&body, &home_b());
    assert_eq!(ms, by_path);
    let hrefs: Vec<&str> = ms.resources.iter().map(|r| r.href.as_str()).collect();
    assert_eq!(hrefs, ["def-calendar/", "qa-work/", "def-addressbook/"]);
    let def = &ms.resources[0];
    assert!(def.calendar);
    assert_eq!(def.components, ["VEVENT", "VJOURNAL", "VTODO"]);
    assert_eq!(def.ctag.as_deref(), Some("\"qa-ctag-1\""));
    assert_eq!(def.etag.as_deref(), Some("\"qa-etag-1\""));
    assert!(ms.resources[2].addressbook && !ms.resources[2].calendar);

    let answer = json(&calendars_answer(&ms.resources));
    let calendars = arr(answer.get("calendars"));
    let names: Vec<&str> = calendars
        .iter()
        .map(|c| c.get("name").as_str().unwrap())
        .collect();
    assert_eq!(names, ["QA Default", "QA Work"]);
    let text = calendars_answer(&ms.resources);
    assert!(!text.contains(PRINCIPAL) && !text.contains("qa-calendar.invalid"));
}

#[test]
fn home_matching_compares_decoded_segments() {
    let home = Home::new("/caldav/qa%40example.test/").unwrap();
    assert_eq!(
        home.relative("/caldav/qa@example.test/def-calendar/")
            .as_deref(),
        Some("def-calendar/")
    );
    assert_eq!(
        home.relative("/caldav/qa%40example.test/def-calendar/qa%20one.ics")
            .as_deref(),
        Some("def-calendar/qa%20one.ics")
    );
    assert_eq!(home.relative("/caldav/qa@example.test/"), None);
    assert_eq!(home.relative("/caldav/qa-other/def-calendar/"), None);
    assert_eq!(home.relative("/caldav/"), None);
    assert_eq!(home.relative("def-calendar/"), None);
    assert_eq!(
        home.relative("/caldav/qa@example.test/def-calendar/a%2Fb.ics"),
        None
    );
    assert!(Home::new("relative/path/").is_none());
    // A home with no segment would hold every href on the server.
    for empty in [
        "/",
        "//",
        "https://qa-calendar.invalid/",
        "https://qa-calendar.invalid",
        "/%2F/",
    ] {
        assert!(Home::new(empty).is_none(), "{empty}");
        assert_eq!(
            read_multistatus("<d:multistatus xmlns:d=\"DAV:\"/>", empty)
                .unwrap_err()
                .message,
            "The calendar home address is not usable.",
            "{empty}"
        );
    }
    assert!(home.contains("/caldav/qa%40example.test/"));
    assert!(home.contains("https://qa-calendar.invalid/caldav/qa@example.test/def-calendar/x.ics"));
    assert!(!home.contains("/caldav/qa-other/"));
    assert!(!home.contains("/caldav/"));
    assert!(Home::new("ftp://qa.invalid/caldav/").is_none());
    assert!(Home::new("/caldav/%2e%2e/").is_none());
    assert_eq!(
        request_path(HOME_A, "personal/qa-standup.ics"),
        "/remote.php/dav/calendars/qa-user/personal/qa-standup.ics"
    );
    assert_eq!(
        request_path(&format!("/caldav/{PRINCIPAL}"), "def-calendar/"),
        format!("/caldav/{PRINCIPAL}/def-calendar/")
    );
}

// --- multistatus: events, to-dos, contacts ---------------------------------------------------

const STANDUP_ICS: &[&str] = &[
    "BEGIN:VCALENDAR",
    "VERSION:2.0",
    "PRODID:-//QA//fixture//EN",
    "BEGIN:VEVENT",
    "UID:qa-standup-1",
    "DTSTAMP:20261101T080000Z",
    "DTSTART;TZID=Europe/Berlin:20261116T093000",
    "DTEND;TZID=Europe/Berlin:20261116T094500",
    "SUMMARY:QA standup & review <weekly>",
    "LOCATION:Room QA\\, 2nd floor",
    "RRULE:FREQ=WEEKLY;BYDAY=MO",
    "END:VEVENT",
    "END:VCALENDAR",
];

fn offsite_ics() -> String {
    let description = format!("QA agenda {}", "x".repeat(600));
    // Folded as a server would send it.
    let line = format!("DESCRIPTION:{description}");
    let folded = calendar_tools::ical::fold(&line);
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:qa-offsite\r\nDTSTART;VALUE=DATE:20261118\r\nDTEND;VALUE=DATE:20261119\r\nSUMMARY:QA offsite\r\n{folded}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn response(href: &str, etag: &str, data_element: &str, data: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>{}</d:getetag><{data_element}>{}</{data_element}></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
        escape(etag),
        escape(data)
    )
}

fn multistatus(responses: &[String]) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:cal=\"urn:ietf:params:xml:ns:caldav\" xmlns:card=\"urn:ietf:params:xml:ns:carddav\">{}</d:multistatus>",
        responses.concat()
    )
}

#[test]
fn events_today_s_server() {
    let body = multistatus(&[
        response(
            "/remote.php/dav/calendars/qa-user/personal/qa-offsite.ics",
            "\"qa-e2\"",
            "cal:calendar-data",
            &offsite_ics(),
        ),
        response(
            "/remote.php/dav/calendars/qa-user/personal/qa-standup.ics",
            "\"qa-e1\"",
            "cal:calendar-data",
            &crlf(STANDUP_ICS),
        ),
        response(
            "/remote.php/dav/calendars/qa-user/personal/qa-broken.ics",
            "\"qa-e3\"",
            "cal:calendar-data",
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
    ]);
    let ms = read(&body, HOME_A);
    assert_eq!(ms.resources.len(), 3);
    assert_eq!(ms.resources[1].etag.as_deref(), Some("\"qa-e1\""));
    // XML end-of-line handling may turn CRLF into LF; the reader takes either.
    assert!(ms.resources[1]
        .calendar_data
        .as_deref()
        .unwrap()
        .contains("SUMMARY:QA standup & review <weekly>"));

    let answer = json(&events_answer(&ms.resources, ms.complete));
    let events = arr(answer.get("events"));
    assert_eq!(events.len(), 2);
    assert_eq!(answer.get("complete").as_bool(), Some(true));
    assert_eq!(answer.get("unreadable").as_num(), Some(1.0));
    // Sorted by start.
    let standup = &events[0];
    assert_eq!(
        standup.get("href").as_str(),
        Some("personal/qa-standup.ics")
    );
    assert_eq!(
        standup.get("summary").as_str(),
        Some("QA standup & review <weekly>")
    );
    assert_eq!(standup.get("start").as_str(), Some("2026-11-16T09:30:00"));
    assert_eq!(standup.get("end").as_str(), Some("2026-11-16T09:45:00"));
    assert_eq!(standup.get("timeZone").as_str(), Some("Europe/Berlin"));
    assert_eq!(standup.get("location").as_str(), Some("Room QA, 2nd floor"));
    assert_eq!(standup.get("repeats").as_bool(), Some(true));
    assert!(standup.get("allDay").is_nullish());
    assert!(standup.get("etag").is_nullish());

    let offsite = &events[1];
    assert_eq!(offsite.get("start").as_str(), Some("2026-11-18"));
    assert_eq!(offsite.get("allDay").as_bool(), Some(true));
    let description = offsite.get("description").as_str().unwrap();
    assert_eq!(description.chars().count(), MAX_DESCRIPTION_CHARS);
    assert!(description.starts_with("QA agenda xxx"));
    assert!(description.ends_with('…'));
    assert!(offsite.get("repeats").is_nullish());
}

#[test]
fn events_proxied_calendar_server_with_cdata_and_missing_objects() {
    let ics = crlf(&[
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "BEGIN:VEVENT",
        "UID:qa-1on1",
        "DTSTART:20261117T080000Z",
        "DTEND:20261117T083000Z",
        "SUMMARY:QA 1:1",
        "STATUS:CONFIRMED",
        "END:VEVENT",
        "END:VCALENDAR",
    ]);
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<multistatus xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
<response><href>/caldav/{PRINCIPAL}/def-calendar/qa-1on1.ics</href><propstat><prop><getetag>"qa-b1"</getetag><C:calendar-data><![CDATA[{ics}]]></C:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>
<response><href>/caldav/{PRINCIPAL}/def-calendar/qa-gone.ics</href><status>HTTP/1.1 404 Not Found</status></response>
<response><href>/caldav/9b2b0e7c-0000-4000-8000-00000000qa01/def-calendar/qa-other.ics</href><propstat><prop><getetag>"x"</getetag><C:calendar-data>{ics}</C:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>
</multistatus>"#
    );
    let ms = read(&body, &home_b());
    let hrefs: Vec<&str> = ms.resources.iter().map(|r| r.href.as_str()).collect();
    assert_eq!(
        hrefs,
        ["def-calendar/qa-1on1.ics", "def-calendar/qa-gone.ics"]
    );
    assert_eq!(ms.outside, 1);
    assert!(ms.complete && !ms.truncated);
    assert_eq!(ms.resources[0].etag.as_deref(), Some("\"qa-b1\""));
    assert_eq!(ms.resources[1].calendar_data, None);

    let answer = json(&events_answer(&ms.resources, ms.complete));
    let events = arr(answer.get("events"));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get("href").as_str(),
        Some("def-calendar/qa-1on1.ics")
    );
    assert_eq!(
        events[0].get("start").as_str(),
        Some("2026-11-17T08:00:00Z")
    );
    assert_eq!(events[0].get("status").as_str(), Some("CONFIRMED"));
    assert!(answer.get("unreadable").is_nullish());

    // The listed href goes back into calendar_get and to the right path.
    let href = events[0].get("href").as_str().unwrap();
    let Call::Get { href } =
        parse(calendar_tools::GET, &format!(r#"{{"href":"{href}"}}"#)).unwrap()
    else {
        panic!("not a get");
    };
    assert_eq!(
        request_path(&format!("/caldav/{PRINCIPAL}/"), &href),
        format!("/caldav/{PRINCIPAL}/def-calendar/qa-1on1.ics")
    );
    let got = json(&object_answer(&href, &ics).unwrap());
    assert_eq!(got.get("event").get("summary").as_str(), Some("QA 1:1"));
}

#[test]
fn events_answer_is_bounded() {
    let responses: Vec<String> = (0..MAX_EVENTS + 5)
        .map(|i| {
            let ics = crlf(&[
                "BEGIN:VCALENDAR",
                "BEGIN:VEVENT",
                &format!("UID:qa-{i}"),
                &format!("DTSTART:202611{:02}T090000Z", 1 + i % 28),
                "SUMMARY:QA bulk",
                "END:VEVENT",
                "END:VCALENDAR",
            ]);
            response(
                &format!("{HOME_A}personal/qa-{i}.ics"),
                "\"e\"",
                "cal:calendar-data",
                &ics,
            )
        })
        .collect();
    let ms = read(&multistatus(&responses), HOME_A);
    let answer = json(&events_answer(&ms.resources, ms.complete));
    assert_eq!(arr(answer.get("events")).len(), MAX_EVENTS);
    assert_eq!(answer.get("complete").as_bool(), Some(false));
    // A source already cut is never complete.
    let answer = json(&events_answer(&ms.resources[..2], false));
    assert_eq!(answer.get("complete").as_bool(), Some(false));
}

#[test]
fn todos_open_and_done() {
    let open = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VTODO",
        "UID:qa-open",
        "SUMMARY:QA open item",
        "DUE;TZID=Europe/Berlin:20261120T170000",
        "PERCENT-COMPLETE:40",
        "STATUS:IN-PROCESS",
        "END:VTODO",
        "END:VCALENDAR",
    ]);
    // Done by status only: a server's is-not-defined COMPLETED filter keeps it.
    let done = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VTODO",
        "UID:qa-done",
        "SUMMARY:QA done item",
        "STATUS:COMPLETED",
        "END:VTODO",
        "END:VCALENDAR",
    ]);
    let body = format!(
        r#"<multistatus xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
<response><href>/caldav/{PRINCIPAL}/def-calendar/qa-open.ics</href><propstat><prop><getetag>"t1"</getetag><C:calendar-data>{}</C:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>
<response><href>/caldav/{PRINCIPAL}/def-calendar/qa-done.ics</href><propstat><prop><getetag>"t2"</getetag><C:calendar-data>{}</C:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>
</multistatus>"#,
        escape(&open),
        escape(&done)
    );
    let ms = read(&body, &home_b());
    let answer = json(&todos_answer(&ms.resources, false, ms.complete));
    let todos = arr(answer.get("todos"));
    assert_eq!(todos.len(), 1);
    let t = &todos[0];
    assert_eq!(t.get("href").as_str(), Some("def-calendar/qa-open.ics"));
    assert_eq!(t.get("summary").as_str(), Some("QA open item"));
    assert_eq!(t.get("due").as_str(), Some("2026-11-20T17:00:00"));
    assert_eq!(t.get("timeZone").as_str(), Some("Europe/Berlin"));
    assert_eq!(t.get("percentComplete").as_num(), Some(40.0));
    assert_eq!(t.get("done").as_bool(), Some(false));

    let answer = json(&todos_answer(&ms.resources, true, ms.complete));
    let todos = arr(answer.get("todos"));
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[1].get("done").as_bool(), Some(true));

    let got = json(&object_answer("def-calendar/qa-done.ics", &done).unwrap());
    assert_eq!(got.get("todo").get("done").as_bool(), Some(true));
    assert!(object_answer("contacts/qa.vcf", "BEGIN:VCARD\r\nFN:QA\r\nEND:VCARD\r\n").is_err());
}

fn card(lines: &[&str]) -> String {
    crlf(lines)
}

#[test]
fn contacts_in_both_shapes() {
    let one = card(&[
        "BEGIN:VCARD",
        "VERSION:3.0",
        "FN:QA Person One",
        "EMAIL;TYPE=INTERNET:qa-user@example.test",
        "TEL;TYPE=CELL:+1 555 0100",
        "ORG:QA Org",
        "END:VCARD",
    ]);
    let two = card(&[
        "BEGIN:VCARD",
        "VERSION:4.0",
        "N:Two;QA;;;",
        "EMAIL:qa-two@example.test",
        "END:VCARD",
    ]);
    let body_a = multistatus(&[response(
        "/remote.php/dav/addressbooks/users/qa-user/contacts/qa-one.vcf",
        "\"c1\"",
        "card:address-data",
        &one,
    )]);
    let ms = read(&body_a, "/remote.php/dav/addressbooks/users/qa-user/");
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    let contacts = arr(answer.get("contacts"));
    assert_eq!(contacts.len(), 1);
    assert_eq!(
        contacts[0].get("href").as_str(),
        Some("contacts/qa-one.vcf")
    );
    assert_eq!(contacts[0].get("name").as_str(), Some("QA Person One"));
    assert_eq!(
        arr(contacts[0].get("emails"))[0].as_str(),
        Some("qa-user@example.test")
    );
    assert_eq!(
        arr(contacts[0].get("phones"))[0].as_str(),
        Some("+1 555 0100")
    );
    assert_eq!(contacts[0].get("org").as_str(), Some("QA Org"));

    let body_b = format!(
        r#"<multistatus xmlns="DAV:" xmlns:CR="urn:ietf:params:xml:ns:carddav"><response><href>/carddav/{PRINCIPAL}/def-addressbook/qa-two.vcf</href><propstat><prop><getetag>"c2"</getetag><CR:address-data>{}</CR:address-data></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#,
        escape(&two)
    );
    let ms = read(
        &body_b,
        &format!("https://qa-calendar.invalid/carddav/{PRINCIPAL}/"),
    );
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    let contacts = arr(answer.get("contacts"));
    assert_eq!(
        contacts[0].get("href").as_str(),
        Some("def-addressbook/qa-two.vcf")
    );
    assert_eq!(contacts[0].get("name").as_str(), Some("QA Two"));
    assert!(contacts[0].get("phones").is_nullish());

    let many: Vec<String> = (0..MAX_CONTACTS + 3)
        .map(|i| {
            response(
                &format!("/carddav/{PRINCIPAL}/def-addressbook/qa-{i}.vcf"),
                "\"c\"",
                "card:address-data",
                &card(&["BEGIN:VCARD", &format!("FN:QA {i}"), "END:VCARD"]),
            )
        })
        .collect();
    let ms = read(&multistatus(&many), &format!("/carddav/{PRINCIPAL}/"));
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    assert_eq!(arr(answer.get("contacts")).len(), MAX_CONTACTS);
    assert_eq!(answer.get("complete").as_bool(), Some(false));
}

// --- multistatus refusals and bounds ---------------------------------------------------------

#[test]
fn multistatus_refusals() {
    let unreadable = "The calendar server's answer could not be read.";
    for bad in [
        "",
        "not xml",
        "<d:propfind xmlns:d=\"DAV:\"/>",
        "<multistatus/>",
        "<multistatus xmlns=\"urn:qa\"/>",
        "<!DOCTYPE d [<!ENTITY qa \"x\">]><d:multistatus xmlns:d=\"DAV:\">&qa;</d:multistatus>",
        "<d:multistatus xmlns:d=\"DAV:\"><d:response>",
    ] {
        assert_eq!(
            read_multistatus(bad, HOME_A).unwrap_err().message,
            unreadable,
            "{bad}"
        );
    }
    let huge = format!(
        "<d:multistatus xmlns:d=\"DAV:\">{}</d:multistatus>",
        " ".repeat(MAX_MULTISTATUS_BYTES)
    );
    assert_eq!(
        read_multistatus(&huge, HOME_A).unwrap_err().message,
        "The calendar server's answer is too large."
    );
    assert_eq!(
        read_multistatus("<d:multistatus xmlns:d=\"DAV:\"/>", "personal/")
            .unwrap_err()
            .message,
        "The calendar home address is not usable."
    );
    // An empty answer is an empty, complete list.
    let empty = read("<d:multistatus xmlns:d=\"DAV:\"/>", HOME_A);
    assert!(empty.resources.is_empty() && empty.complete);
}

#[test]
fn multistatus_is_bounded_in_responses() {
    let responses: Vec<String> = (0..MAX_RESOURCES + 2)
        .map(|i| format!("<d:response><d:href>{HOME_A}personal/qa-{i}.ics</d:href></d:response>"))
        .collect();
    let body = format!(
        "<d:multistatus xmlns:d=\"DAV:\">{}</d:multistatus>",
        responses.concat()
    );
    let ms = read(&body, HOME_A);
    assert_eq!(ms.resources.len(), MAX_RESOURCES);
    assert!(!ms.complete);
}

/// A response for the request-URI itself with status 507: the server cut its answer.
fn insufficient_storage(href: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 507 Insufficient Storage</d:status></d:response>"
    )
}

fn qa_cards(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            response(
                &format!("/carddav/{PRINCIPAL}/def-addressbook/qa-{i}.vcf"),
                "\"c\"",
                "card:address-data",
                &card(&["BEGIN:VCARD", &format!("FN:QA {i}"), "END:VCARD"]),
            )
        })
        .collect()
}

#[test]
fn contacts_cut_by_the_server_are_not_complete() {
    let home = format!("/carddav/{PRINCIPAL}/");
    // Exactly 25 contacts and nothing more: complete.
    let ms = read(&multistatus(&qa_cards(MAX_CONTACTS)), &home);
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    assert_eq!(arr(answer.get("contacts")).len(), MAX_CONTACTS);
    assert_eq!(answer.get("complete").as_bool(), Some(true));

    // 25 contacts and a 507 on the address book itself: not complete.
    let mut responses = qa_cards(MAX_CONTACTS);
    responses.push(insufficient_storage(&format!(
        "/carddav/{PRINCIPAL}/def-addressbook/"
    )));
    let ms = read(&multistatus(&responses), &home);
    assert!(ms.truncated && !ms.complete);
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    assert_eq!(arr(answer.get("contacts")).len(), MAX_CONTACTS);
    assert_eq!(answer.get("complete").as_bool(), Some(false));

    // The 26th contact the limit lets through: not complete either.
    let ms = read(&multistatus(&qa_cards(CONTACTS_QUERY_LIMIT)), &home);
    assert!(!ms.truncated);
    let answer = json(&contacts_answer(&ms.resources, ms.complete));
    assert_eq!(arr(answer.get("contacts")).len(), MAX_CONTACTS);
    assert_eq!(answer.get("complete").as_bool(), Some(false));
}

#[test]
fn events_and_todos_cut_by_the_server_are_not_complete() {
    let ics = crlf(&[
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        "UID:qa-one",
        "DTSTART:20261116T090000Z",
        "SUMMARY:QA one",
        "END:VEVENT",
        "BEGIN:VTODO",
        "UID:qa-todo",
        "SUMMARY:QA todo",
        "END:VTODO",
        "END:VCALENDAR",
    ]);
    // The 507 may name the request-URI by URL; it counts wherever it points.
    let body = multistatus(&[
        response(
            &format!("{HOME_A}personal/qa-one.ics"),
            "\"e\"",
            "cal:calendar-data",
            &ics,
        ),
        insufficient_storage(
            "https://qa-calendar.invalid/remote.php/dav/calendars/qa-user/personal/",
        ),
    ]);
    let ms = read(&body, HOME_A);
    assert!(ms.truncated && !ms.complete);
    let events = json(&events_answer(&ms.resources, ms.complete));
    assert_eq!(arr(events.get("events")).len(), 1);
    assert_eq!(events.get("complete").as_bool(), Some(false));
    let todos = json(&todos_answer(&ms.resources, false, ms.complete));
    assert_eq!(arr(todos.get("todos")).len(), 1);
    assert_eq!(todos.get("complete").as_bool(), Some(false));
}

#[test]
fn an_answer_with_nothing_under_the_home_says_the_address_looks_wrong() {
    let body = multistatus(&[
        response(
            "/remote.php/dav/calendars/qa-other/personal/qa.ics",
            "\"e\"",
            "cal:calendar-data",
            &crlf(STANDUP_ICS),
        ),
        response(
            &format!("/caldav/{PRINCIPAL}/def-calendar/qa.ics"),
            "\"e\"",
            "cal:calendar-data",
            &crlf(STANDUP_ICS),
        ),
    ]);
    assert_eq!(
        read_multistatus(&body, HOME_A).unwrap_err().message,
        calendar_tools::dav::WRONG_HOME
    );
    // The home itself alone is an empty, complete list (a calendar home with no calendars).
    let home_only = format!(
        "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>{HOME_A}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
    );
    let ms = read(&home_only, HOME_A);
    assert!(ms.resources.is_empty() && ms.complete && ms.outside == 0);
}
