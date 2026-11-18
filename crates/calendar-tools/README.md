# calendar-tools (noevia#2767, slice L)

noevia's own calendar, to-do and contact tools over CalDAV (RFC 4791) and CardDAV (RFC 6352),
replacing the external Calendar, Tasks and Contacts boxes. One client serves both server path
shapes seen so far: `/remote.php/dav/calendars/<user>/<calendar>/` and the proxied calendar
server's `/caldav/<principal uuid>/<calendar>/` (`/carddav/…` for address books).

This crate is **inert and pure**: a leaf crate nothing depends on, no binary, no transport, no
wiring, no clock and no randomness. It holds:

* the box definition `calendar` (server `noevia`), with JSON Schemas (`additionalProperties:
  false`) and `manifest_line()` in the tool-box manifest shape:
  * reads: `calendar_list`, `calendar_events` (`start`, `end`: a date or an RFC 3339 time with a
    zone; end after start, at most 31 days; optional `calendar`), `calendar_todos` (optional
    `include_done`), `calendar_get` (`href`), `contacts_search` (`query`, 1 to 100 characters);
  * writes (`write: true`; the host puts each behind the person's approval):
    `calendar_create_event` (`calendar`, `summary`, `start` + `end`, or `date` with optional
    `end_date` for an all-day event, optional `location`, `description`),
    `calendar_update_event` (`href` and only the fields to change; an empty location or
    description removes it), `calendar_delete_event` (`href`), `calendar_create_todo`
    (`calendar`, `summary`, optional `due`), `calendar_complete_todo` (`href`);
* strict argument parsing (`parse`): unknown tools and keys, wrong types, strings over 500 bytes
  (descriptions over 8 KiB), control characters in one-line fields, bad dates, an end not after
  its start, a range over 31 days, an event over 366 days, timing given two ways at once, and
  bad hrefs are refused with short model-facing messages;
* hrefs (`href`): always relative to the account's calendar or address-book home, never an
  absolute URL or path. The server's percent-encoding is kept, and the decoded form is checked:
  valid escapes and UTF-8, no control character, no `.`/`..` segment, no encoded `/` or `\`, no
  empty segment, and unchanged by the storage path rule (`storage-path`). A calendar href is one
  segment (`personal/`), an object href a calendar's segment and a name (`personal/x.ics`);
* request bodies (`dav`): `PROPFIND` Depth 1 for a calendar home (`resourcetype`, `displayname`,
  `supported-calendar-component-set`, `getctag`, `getetag`), `REPORT` calendar-query for
  `VEVENT` with a UTC `time-range`, for `VTODO` (with `is-not-defined` `COMPLETED` unless
  `include_done`), and addressbook-query with `text-match` on `FN` or `EMAIL` (`anyof`) and a
  result limit of 26, one more than an answer lists, so a cut list shows. Every value is
  XML-escaped;
* a multistatus reader (`dav::read_multistatus`, roxmltree, no DTD): at most 4 MiB, 200 000
  nodes and 1 000 responses; per response its href made relative to the home (responses outside
  the home, the home itself and hrefs the tools would refuse are skipped) and the properties of
  its `200` propstat only: `getetag`, `displayname`, `resourcetype` (collection, calendar,
  address book), supported components, `getctag`, `calendar-data`, `address-data`. A response
  whose own status is 507 (the server cut its answer) marks it `truncated` and not `complete`,
  so no answer built from it claims to be complete. Responses outside the home are counted
  (`outside`); an answer with some outside and none under the home is refused as "the calendar
  address looks wrong". A home path with no segment (`/`) is refused;
* a bounded iCalendar (RFC 5545) and vCard (3.0/4.0) reader and writer (`ical`, `objects`):
  unfolding (CRLF or LF, space or tab), names (with vCard groups), parameters (quoted values),
  TEXT escaping, writing with CRLF and 75-octet folding that never splits a UTF-8 character.
  A property read is written back exactly as read unless it was changed, so updating an event
  keeps every unknown property and component (time zones, alarms, overrides) and changes only
  the named fields; completing a to-do sets `STATUS:COMPLETED`, `COMPLETED` (the caller's
  time) and `PERCENT-COMPLETE:100`. Changing the time of a repeating event (`RRULE`, `RDATE`
  or an override of one occurrence) and completing a repeating to-do are refused: nothing
  here expands recurrences, so they would move or complete every occurrence. Its other fields
  can still change. `check_event_for_delete` accepts only one `VCALENDAR` holding one `VEVENT`
  master (its overrides and time zones allowed) and nothing else; the transport slice runs it
  on the `GET` body whose ETag it sends in the DELETE's `If-Match`. New objects carry `PRODID:-//noevia//calendar-tools//EN`,
  `VERSION:2.0`, and the caller's UID and DTSTAMP; a new object's href is `<calendar>/<uid>.ics`;
* model-facing summaries (`summary`, js-json): calendars, events, to-dos and contacts as small
  JSON objects with every text capped (descriptions at 500 characters), at most 50 events,
  50 to-dos and 25 contacts per answer, with `complete` and a count of unreadable objects. No
  output names the server, the home address, an ETag or a credential.

No recurrence expansion: a repeating event shows once (its master component), marked
`repeats`. Times are shown as written (a date, a floating time, UTC, or a time with its
`TZID`); new and changed timed events are written in UTC. An update does not bump `SEQUENCE`,
`DTSTAMP` or `LAST-MODIFIED`.

Later slices: `REPORT` in the owned child and the engine's calls over `Transport` (PUT with
`If-None-Match: *` for a new object, PUT/DELETE with `If-Match` for a change, a 412 answering
"changed meanwhile"), then wiring behind a default-off switch, then an owner recording. Contact
writes, invitations, availability and calendar management are not in these slices.

Tests: `tests/tools.rs` (tool table, schemas, every refusal, time arithmetic), `tests/ical.rs`
(escaping, folding round trips with multibyte characters at the fold point, exact new objects,
unknown-property preservation, completion, vCard 3.0/4.0), `tests/dav.rs` (request bodies,
multistatus answers in both path shapes, summaries and bounds). Synthetic QA data only.
