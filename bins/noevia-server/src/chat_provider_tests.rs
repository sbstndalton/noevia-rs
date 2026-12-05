//! chat_provider.rs tests (noevia#2996 stage A2). Synthetic keys and QA rows only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use chat_upstream::binding::{recheck, Binding, Now, Recheck};
use chat_upstream::host::Rows;
use std::sync::Mutex;

const USER: &str = "00000000-0000-4000-8000-0000000000aa";
const OTHER: &str = "00000000-0000-4000-8000-0000000000bb";
const URL: &str = "https://qa-provider.example/v1/chat/completions";

/// An account store from a script: the account's state as of each read.
struct Script(Mutex<Option<User>>);

impl Script {
    fn member() -> Script {
        Script(Mutex::new(Some(member())))
    }
    fn admin() -> Script {
        Script(Mutex::new(Some(User {
            id: Some(USER.into()),
            admin: true,
        })))
    }
    fn set(&self, u: Option<User>) {
        *self.0.lock().unwrap() = u;
    }
}

impl Accounts for &Script {
    fn active(&self, _id: &str) -> Option<User> {
        self.0.lock().unwrap().clone()
    }
}

fn keys() -> SecretKeys {
    SecretKeys::from_existing_bytes(zeroize::Zeroizing::new(vec![7u8; 32]), None).unwrap()
}

/// `enc:v1` (no binding).
fn sealed(k: &SecretKeys, plain: &str) -> String {
    k.seal(plain, None, &[1u8; 12]).unwrap()
}

/// `enc:v2` bound to `owner`'s file (`None`: the shared file) and row `row`.
fn bound(k: &SecretKeys, owner: Option<&str>, row: &str, plain: &str) -> String {
    let who = match owner {
        Some(a) => secret_envelope::Owner::Account(a),
        None => secret_envelope::Owner::Shared,
    };
    let b = secret_envelope::Binding::provider_key(who, row).unwrap();
    k.seal_bound(plain, &b, &[2u8; 12]).unwrap()
}

fn write_rows(dir: &Path, shared: bool, rows: &str) {
    let file = if shared {
        dir.join("shared-providers.json")
    } else {
        let d = dir.join("users").join(USER);
        std::fs::create_dir_all(&d).unwrap();
        d.join("providers.json")
    };
    std::fs::write(file, format!(r#"{{"providers":[{rows}]}}"#)).unwrap();
}

fn row_with(id: &str, key: &str, base: &str, extra: &str) -> String {
    format!(r#"{{"id":"{id}","label":"QA provider","baseUrl":"{base}","apiKey":"{key}"{extra}}}"#)
}

fn own_row(key: &str, base: &str, extra: &str) -> String {
    row_with("qa-provider", key, base, extra)
}

fn frame(extra: &str) -> Prepared {
    let f = js_json::parse(&format!(
        r#"{{"type":"prepared","v":1,"startedAt":1,"model":"qa-model","effort":"default",
"provider":{{"id":"qa-provider","label":"QA provider","localEngine":false,"capabilities":null}},
"upstreamUrl":"{URL}","limitScope":"qa","messages":[],"tools":[],"routes":[],
"writes":[],"public":[],"automaticOnlyWrites":[],"managerEnabled":false,"modelLease":false,
"chat":{{"id":"qa-chat","key":"qa-chat","grantScope":"chat","grantHolder":null,"recentWrites":[],
"title":{{"chatId":"qa-chat","firstMessage":"QA","enabled":false}}}},
"turn":{{"message":"QA","streamIdleMs":0}}{extra}}}"#
    ))
    .unwrap();
    Prepared::read(&f).unwrap_or_else(|e| panic!("{e:?}"))
}

const HOSTED: &str = r#","runtimeLimit":{"tokens":32768,"source":"Default for hosted providers"}"#;

fn row(json: &str) -> JValue {
    js_json::parse(json).unwrap()
}

fn facts<'a>(user: Option<&'a User>, row: Option<&'a JValue>, origins: &'a str) -> Facts<'a> {
    Facts {
        offered: true,
        default_id: "default",
        user,
        row,
        member_origins: origins,
        now_ms: 1_000.0,
        egress_offered: false,
        cloud_provider: None,
    }
}

fn member() -> User {
    User {
        id: Some(USER.into()),
        admin: false,
    }
}

fn front_rows<'a>(script: &'a Script, dir: &Path, k: Option<SecretKeys>) -> FrontRows<&'a Script> {
    FrontRows::new(
        script,
        dir.to_path_buf(),
        USER.into(),
        "default".into(),
        k,
        true,
    )
}

#[test]
fn without_the_offer_or_on_the_default_row_the_turn_runs_as_before() {
    let u = member();
    let r = row(&own_row("", "https://qa-provider.example/v1", ""));
    let mut f = facts(Some(&u), Some(&r), "https://qa-provider.example");
    f.offered = false;
    // Switch off: today's path, whatever the frame says (core never hands such a turn off then).
    assert_eq!(plan(&frame(HOSTED), &f), Plan::Plain);
    assert_eq!(plan(&frame(""), &f), Plan::Plain);
    // The default row: today's path with the switch on too (its deployment key stays core's).
    f.offered = true;
    let mut local = frame("");
    local.provider.id = "default".into();
    assert_eq!(plan(&local, &f), Plan::Plain);
}

#[test]
fn a_member_own_row_is_cut_and_bound_to_the_frame() {
    let u = member();
    let r = row(&own_row("", "https://qa-provider.example/v1/", ""));
    let p = frame(HOSTED);
    let Plan::Provider(c) = plan(
        &p,
        &facts(Some(&u), Some(&r), "https://qa-provider.example"),
    ) else {
        panic!("not cut")
    };
    assert_eq!(c.target.url, URL);
    assert_eq!(c.binding.user, USER);
    assert_eq!(c.binding.provider_id, "qa-provider");
    assert_eq!(c.binding.model, "qa-model");
    assert_eq!(c.binding.chat_key.as_deref(), Some("qa-chat"));
    assert!((c.binding.expires_ms - (1_000.0 + BINDING_MS)).abs() < f64::EPSILON);
    // A stated context is the limit the frame must carry.
    let r = row(&own_row(
        "",
        "https://qa-provider.example",
        r#","contextTokens":65536"#,
    ));
    let f = facts(Some(&u), Some(&r), "https://qa-provider.example");
    assert_eq!(plan(&p, &f), Plan::Refuse(LIMIT));
    let stated = frame(r#","runtimeLimit":{"tokens":65536,"source":"Provider setting"}"#);
    assert!(matches!(plan(&stated, &f), Plan::Provider(_)));
}

#[test]
fn a_frame_that_disagrees_with_the_row_is_refused() {
    let u = member();
    let r = row(&own_row("", "https://qa-provider.example/v1", ""));
    let f = facts(Some(&u), Some(&r), "https://qa-provider.example");
    assert_eq!(plan(&frame(""), &f), Plan::Refuse(LIMIT), "no runtimeLimit");
    let mut leased = frame(HOSTED);
    leased.model_lease = true;
    assert_eq!(plan(&leased, &f), Plan::Refuse(LOCAL_ENGINE));
    let mut titled = frame(HOSTED);
    titled.title.enabled = true;
    assert_eq!(plan(&titled, &f), Plan::Refuse(LOCAL_ENGINE));
    let mut managed = frame(HOSTED);
    managed.manager_enabled = true;
    assert_eq!(plan(&managed, &f), Plan::Refuse(LOCAL_ENGINE));
    let mut moved = frame(HOSTED);
    moved.upstream_url = "https://elsewhere.example/v1/chat/completions".into();
    assert_eq!(plan(&moved, &f), Plan::Refuse(ADDRESS));
    let r2 = row(&own_row("", "https://qa-provider.example/other", ""));
    let f2 = facts(Some(&u), Some(&r2), "https://qa-provider.example");
    assert_eq!(plan(&frame(HOSTED), &f2), Plan::Refuse(ADDRESS));
}

#[test]
fn node_refusals_and_missing_facts_are_refused() {
    let u = member();
    let r = row(&own_row("", "https://qa-provider.example/v1", ""));
    // A member's own row whose origin is not approved: Node answers 400.
    assert_eq!(
        plan(&frame(HOSTED), &facts(Some(&u), Some(&r), "")),
        Plan::Refuse(NODE_REFUSES)
    );
    // An administrator's turn is not held to the member list.
    let admin = User {
        id: Some(USER.into()),
        admin: true,
    };
    assert!(matches!(
        plan(&frame(HOSTED), &facts(Some(&admin), Some(&r), "")),
        Plan::Provider(_)
    ));
    // A shared row is not the member's own: no origin check.
    let shared = row(&own_row(
        "",
        "https://qa-provider.example/v1",
        r#","shared":true"#,
    ));
    assert!(matches!(
        plan(&frame(HOSTED), &facts(Some(&u), Some(&shared), "")),
        Plan::Provider(_)
    ));
    let origins = "https://qa-provider.example";
    assert_eq!(
        plan(&frame(HOSTED), &facts(None, Some(&r), origins)),
        Plan::Refuse(NO_ACCOUNT)
    );
    assert_eq!(
        plan(&frame(HOSTED), &facts(Some(&u), None, origins)),
        Plan::Refuse(ROW_MISSING)
    );
    let no_base = row(r#"{"id":"qa-provider","label":"QA provider","baseUrl":7}"#);
    assert_eq!(
        plan(&frame(HOSTED), &facts(Some(&u), Some(&no_base), origins)),
        Plan::Refuse(NODE_THROWS)
    );
    // The sign-in provider is never this front's (read as turned off: Node's own 409).
    let sign_in = row(
        r#"{"id":"qa-provider","kind":"chatgpt-oauth","label":"QA","baseUrl":"https://qa-provider.example"}"#,
    );
    assert_eq!(
        plan(&frame(HOSTED), &facts(Some(&u), Some(&sign_in), origins)),
        Plan::Refuse(NODE_REFUSES)
    );
}

#[test]
fn an_external_row_is_refused_as_core_refuses_it() {
    let u = member();
    let origins = "https://qa-provider.example";
    // Flagged external by the server (a route target's row).
    let flagged = row(&own_row(
        "",
        "https://qa-provider.example/v1",
        r#","external":true"#,
    ));
    assert_eq!(
        plan(&frame(HOSTED), &facts(Some(&u), Some(&flagged), origins)),
        Plan::Refuse(EXTERNAL)
    );
    // Only `true` flags it (provider-egress.cjs reads `external === true`).
    for not_flagged in [
        r#","external":"yes""#,
        r#","external":1"#,
        r#","external":false"#,
    ] {
        let r = row(&own_row("", "https://qa-provider.example/v1", not_flagged));
        assert!(
            matches!(
                plan(&frame(HOSTED), &facts(Some(&u), Some(&r), origins)),
                Plan::Provider(_)
            ),
            "{not_flagged}"
        );
    }
    // A trial-terms host, also behind user information and in another case.
    for base in [
        "https://qa.nvidia.com/v1",
        "https://NVIDIA.com/v1",
        "https://qa:secret@qa.nvidia.com/v1",
    ] {
        assert!(external_row(&row(&own_row("", base, ""))), "{base}");
    }
    assert!(!external_row(&row(&own_row(
        "",
        "https://notnvidia.com/v1",
        ""
    ))));
    assert!(!external_row(&row(&own_row(
        "",
        "https://qa-provider.example/v1",
        ""
    ))));
    // An address the rules cannot be sure about counts as external.
    assert!(external_row(&row(&own_row(
        "",
        "https://xn--qa-provider.example/v1",
        ""
    ))));
    // The sign-in kind is external too.
    assert!(external_row(&row(
        r#"{"id":"qa-provider","kind":"chatgpt-oauth","baseUrl":"https://qa-provider.example"}"#
    )));
}

fn rechecked(rows: &FrontRows<&Script>, b: &Binding) -> Recheck {
    let n = rows.now(b);
    recheck(
        b,
        &Now {
            user: &n.user,
            user_active: n.user_active,
            row: n.row.as_ref(),
            member_own: n.member_own,
            origin_approved: n.origin_approved,
        },
    )
}

/// The re-check over the real provider files: passes as cut; a moved address, a deleted row, a
/// disabled account each fail it; the key is opened per request (rotation picked up; unreadable or
/// empty: none).
#[test]
fn front_rows_read_the_files_as_they_are_now() {
    let dir = tempfile::tempdir().unwrap();
    let k = keys();
    write_rows(
        dir.path(),
        false,
        &own_row(
            &sealed(&k, "qa-key-1"),
            "https://qa-provider.example/v1",
            "",
        ),
    );
    let script = Script::admin();
    let admin = script.0.lock().unwrap().clone().unwrap();
    let found = row_of(dir.path(), USER, "qa-provider", "default", true).expect("own row");
    let Plan::Provider(c) = plan(&frame(HOSTED), &facts(Some(&admin), Some(&found), "")) else {
        panic!("not cut")
    };
    let rows = front_rows(&script, dir.path(), Some(keys()));
    assert_eq!(rechecked(&rows, &c.binding), Recheck::Ok);
    assert_eq!(
        rows.key("qa-provider").as_deref().map(String::as_str),
        Some("qa-key-1")
    );
    assert_eq!(
        rows.key("default"),
        None,
        "the default row's key is never read here"
    );

    // Key rotated: the next request reads the new one; the binding still holds.
    write_rows(
        dir.path(),
        false,
        &own_row(
            &sealed(&k, "qa-key-2"),
            "https://qa-provider.example/v1",
            "",
        ),
    );
    assert_eq!(rechecked(&rows, &c.binding), Recheck::Ok);
    assert_eq!(
        rows.key("qa-provider").as_deref().map(String::as_str),
        Some("qa-key-2")
    );

    // Sealed under another key: unreadable, so no bearer (openProviderKey gives '').
    let other =
        SecretKeys::from_existing_bytes(zeroize::Zeroizing::new(vec![9u8; 32]), None).unwrap();
    write_rows(
        dir.path(),
        false,
        &own_row(
            &sealed(&other, "qa-key-3"),
            "https://qa-provider.example/v1",
            "",
        ),
    );
    assert_eq!(rows.key("qa-provider"), None);
    write_rows(
        dir.path(),
        false,
        &own_row("", "https://qa-provider.example/v1", ""),
    );
    assert_eq!(rows.key("qa-provider"), None);
    assert_eq!(
        front_rows(&script, dir.path(), None).key("qa-provider"),
        None
    );

    // The address moved: the settings changed during this reply.
    write_rows(
        dir.path(),
        false,
        &own_row("", "https://qa-moved.example/v1", ""),
    );
    assert_ne!(rechecked(&rows, &c.binding), Recheck::Ok);
    // The row deleted.
    write_rows(dir.path(), false, "");
    assert_eq!(rechecked(&rows, &c.binding), Recheck::RowGone);
    // Back, then the account disabled.
    write_rows(
        dir.path(),
        false,
        &own_row("", "https://qa-provider.example/v1", ""),
    );
    assert_eq!(rechecked(&rows, &c.binding), Recheck::Ok);
    script.set(None);
    assert_eq!(rechecked(&rows, &c.binding), Recheck::UserChanged);
}

/// noevia#2996: the chat turn's key read opens a key bound to its own row (the account's file or the
/// shared file) and an unbound `enc:v1` key, and never a bound key copied to another row, another
/// account's binding or the other file: those send no bearer.
#[test]
fn front_rows_open_bound_keys_only_on_their_own_row() {
    let dir = tempfile::tempdir().unwrap();
    let k = keys();
    let base = "https://qa-provider.example/v1";
    let mine = bound(&k, Some(USER), "qa-provider", "sk-qa-bound-private");
    let team = bound(&k, None, "qa-shared", "sk-qa-bound-shared");
    let elsewhere = bound(&k, Some(OTHER), "qa-foreign", "sk-qa-other-account");
    write_rows(
        dir.path(),
        false,
        &[
            own_row(&mine, base, ""),
            row_with("qa-unbound", &sealed(&k, "sk-qa-unbound"), base, ""),
            // The same ciphertext on another row of the same file.
            row_with("qa-moved", &mine, base, ""),
            // The shared file's key copied into the account's file.
            row_with("qa-shared-copy", &team, base, ""),
            // Another account's bound key, under the row id it was bound to.
            row_with("qa-foreign", &elsewhere, base, ""),
        ]
        .join(","),
    );
    std::fs::write(
        dir.path().join("shared-providers.json"),
        format!(
            r#"{{"providers":[{},{}]}}"#,
            row_with("qa-shared", &team, base, ""),
            // The account's key copied into the shared file under its own row id.
            row_with("qa-provider-shared", &mine, base, ""),
        ),
    )
    .unwrap();
    let script = Script::admin();
    let rows = front_rows(&script, dir.path(), Some(keys()));
    assert_eq!(
        rows.key("qa-provider").as_deref().map(String::as_str),
        Some("sk-qa-bound-private")
    );
    assert_eq!(
        rows.key("qa-shared").as_deref().map(String::as_str),
        Some("sk-qa-bound-shared")
    );
    assert_eq!(
        rows.key("qa-unbound").as_deref().map(String::as_str),
        Some("sk-qa-unbound")
    );
    for copy in [
        "qa-moved",
        "qa-shared-copy",
        "qa-foreign",
        "qa-provider-shared",
    ] {
        assert_eq!(rows.key(copy), None, "{copy}");
    }
    // The same account file read as another account finds nothing of this one's.
    let as_other = FrontRows::new(
        &script,
        dir.path().to_path_buf(),
        OTHER.into(),
        "default".into(),
        Some(keys()),
        true,
    );
    assert_eq!(as_other.key("qa-provider"), None);
}

/// noevia#2996 review R5: the decrypted provider key leaves `FrontRows` only inside `Zeroizing`
/// (the `Rows::key` contract), so the chat path's copy is wiped when it is dropped.
#[test]
fn front_rows_hands_the_key_out_wiped_on_drop() {
    fn wiped_on_drop<R: Rows>(_: fn(&R, &str) -> Option<zeroize::Zeroizing<String>>) {}
    wiped_on_drop::<FrontRows<&Script>>(<FrontRows<&Script> as Rows>::key);

    let dir = tempfile::tempdir().unwrap();
    let k = keys();
    let mine = bound(&k, Some(USER), "qa-provider", "sk-qa-bound-private");
    write_rows(
        dir.path(),
        false,
        &own_row(&mine, "https://qa-provider.example/v1", ""),
    );
    let script = Script::admin();
    let rows = front_rows(&script, dir.path(), Some(keys()));
    let key: Option<zeroize::Zeroizing<String>> = rows.key("qa-provider");
    assert_eq!(
        key.as_deref().map(String::as_str),
        Some("sk-qa-bound-private")
    );
}

/// A shared row is found in the shared file and reads as shared; the account's own row with the
/// same id does not shadow it, and the default id is never a row here.
#[test]
fn shared_rows_and_the_default_id() {
    let dir = tempfile::tempdir().unwrap();
    write_rows(
        dir.path(),
        true,
        r#"{"id":"qa-provider","label":"QA shared","baseUrl":"https://qa-shared.example"}"#,
    );
    write_rows(
        dir.path(),
        false,
        &own_row("", "https://qa-own.example", ""),
    );
    let r = row_of(dir.path(), USER, "qa-provider", "default", true).unwrap();
    assert_eq!(r.get("baseUrl").as_str(), Some("https://qa-shared.example"));
    assert!(r.get("shared").truthy());
    assert_eq!(row_of(dir.path(), USER, "default", "default", true), None);
    assert_eq!(
        row_of(dir.path(), USER, "qa-missing", "default", true),
        None
    );
    let script = Script::member();
    let (account, row) = read_facts(&&script, dir.path(), USER, "qa-provider", "default", true);
    assert_eq!(account, Some(member()));
    assert!(row.is_some());
    script.set(None);
    assert_eq!(
        read_facts(&&script, dir.path(), USER, "qa-provider", "default", true),
        (None, None),
        "no row is read for an inactive account"
    );
}

/// noevia#2996 R2: an environment with a deployment `base` and `key` (synthetic only).
fn deploy_env(base: &str, key: Option<&str>) -> impl Fn(&str) -> Option<String> {
    let (base, key) = (base.to_owned(), key.map(str::to_owned));
    move |k: &str| match k {
        "DEFAULT_PROVIDER_ID" => Some("qa-default".to_owned()),
        "INFERENCE_BASE_URL" => Some(base.clone()),
        "INFERENCE_API_KEY" => key.clone(),
        _ => None,
    }
}

#[test]
fn the_default_row_key_is_served_only_with_the_switch_for_its_own_local_engine() {
    let local = "http://10.0.0.7:8080/v1";
    let env = deploy_env(local, Some("sk-qa-deploy"));
    assert!(default_key_served(true, local, &env));
    // The router base this front sends to has no `/v1`; the same engine all the same.
    assert!(default_key_served(true, "http://10.0.0.7:8080", &env));
    assert!(default_key_served(true, "http://10.0.0.7:8080/", &env));
    // Switch off: core keeps it (`provider-key`), as before.
    assert!(!default_key_served(false, local, &env));
    // No key (unset, empty, `local`): nothing to lift.
    for none in [None, Some(""), Some("local")] {
        assert!(
            !default_key_served(true, local, deploy_env(local, none)),
            "{none:?}"
        );
    }
    // Another engine than the deployment's own: the key would go where Node does not send it.
    assert!(!default_key_served(true, "http://10.0.0.8:8080", &env));
    assert!(!default_key_served(true, "", &env));
    // An external (here: unknown, an IDNA host) deployment: its tool rules are core's (noevia#2731 item 5).
    let odd = "https://xn--qa-host.example/v1";
    assert!(!default_key_served(
        true,
        odd,
        deploy_env(odd, Some("sk-qa-deploy"))
    ));
}

/// sbstndalton/noevia-rs#843 N2: DefaultKey's Debug prints its address without credentials.
#[test]
fn the_default_key_debug_strips_url_credentials() {
    let k = DefaultKey {
        url: "http://qa-user:qa-pass@10.0.0.7:8080/v1/chat/completions?key=qa-q".into(),
        key: zeroize::Zeroizing::new("sk-qa-deploy".into()),
    };
    let d = format!("{k:?}");
    for secret in ["qa-user", "qa-pass", "qa-q", "sk-qa"] {
        assert!(!d.contains(secret), "{d}");
    }
    assert!(d.contains("10.0.0.7:8080"), "{d}");
}

#[test]
fn the_default_key_goes_only_to_the_turn_s_own_upstream_url() {
    let local = "http://10.0.0.7:8080";
    let url = format!("{local}/v1/chat/completions");
    let default_frame = |upstream: &str| {
        let f = js_json::parse(&format!(
            r#"{{"type":"prepared","v":1,"startedAt":1,"model":"qa-model","effort":"default",
"provider":{{"id":"qa-default","label":"QA default","localEngine":true,"capabilities":null}},
"upstreamUrl":"{upstream}","limitScope":"qa","messages":[],"tools":[],"routes":[],
"writes":[],"public":[],"automaticOnlyWrites":[],"managerEnabled":false,"modelLease":false,
"chat":{{"id":"qa-chat","key":"qa-chat","grantScope":"chat","grantHolder":null,"recentWrites":[],
"title":{{"chatId":"qa-chat","firstMessage":"QA","enabled":false}}}},
"turn":{{"message":"QA","streamIdleMs":0}}}}"#
        ))
        .unwrap();
        Prepared::read(&f).unwrap()
    };
    let env = deploy_env(local, Some("sk-qa-deploy"));
    let p = default_frame(&url);
    let k = DefaultKey::for_turn_in(true, &p, &env).unwrap();
    assert_eq!(
        k.header(&url).unwrap().to_str().unwrap(),
        "Bearer sk-qa-deploy"
    );
    assert!(k.header(&url).unwrap().is_sensitive());
    assert!(k.header("http://10.0.0.7:8080/v1/models").is_none());
    assert!(k
        .header("http://elsewhere.example/v1/chat/completions")
        .is_none());
    assert!(
        !format!("{k:?}").contains("sk-qa"),
        "the key is not in Debug"
    );
    // Switch off, another row, no key, another engine: no bearer.
    assert!(DefaultKey::for_turn_in(false, &p, &env).is_none());
    assert!(DefaultKey::for_turn_in(true, &frame(HOSTED), &env).is_none());
    assert!(DefaultKey::for_turn_in(true, &p, deploy_env(local, Some("local"))).is_none());
    let elsewhere = default_frame("http://10.0.0.8:8080/v1/chat/completions");
    assert_eq!(
        default_key_for(true, local, &env)
            .map(|k| k.as_str().to_owned())
            .as_deref(),
        Some("sk-qa-deploy")
    );
    assert!(default_key_for(false, local, &env).is_none());
    assert!(default_key_for(true, "http://10.0.0.8:8080", &env).is_none());
    assert!(DefaultKey::for_turn_in(true, &elsewhere, &env).is_none());
}

mod client {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A one-answer-per-connection HTTP stub on loopback: counts the requests it got, answers `reply`.
    async fn stub(reply: String) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                counted.fetch_add(1, Ordering::SeqCst);
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let mut got = Vec::new();
                    loop {
                        let Ok(n) = s.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        got.extend_from_slice(buf.get(..n).unwrap_or_default());
                        let text = String::from_utf8_lossy(&got);
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = text
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if got.len() >= end + 4 + len {
                                break;
                            }
                        }
                    }
                    let _ = s.write_all(reply.as_bytes()).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    /// Node's fetch with `redirect: 'error'`: every redirect status comes back as the answer and its
    /// Location is never asked (ProviderHost then ends the request with `fetch failed`).
    #[tokio::test]
    async fn the_provider_client_follows_no_redirect() {
        let (elsewhere, elsewhere_hits) =
            stub("HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".into())
                .await;
        let client = provider_client().unwrap();
        for status in [301u16, 302, 303, 307, 308] {
            let (base, hits) = stub(format!(
                "HTTP/1.1 {status} Moved\r\nlocation: {elsewhere}/v1/chat/completions\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            ))
            .await;
            let answer = client
                .post(format!("{base}/v1/chat/completions"))
                .header("content-type", "application/json")
                .body(r#"{"model":"qa-model"}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status().as_u16(), status);
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
        assert_eq!(
            elsewhere_hits.load(Ordering::SeqCst),
            0,
            "a redirect was followed"
        );
    }

    const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";
    const METADATA: std::net::IpAddr =
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(169, 254, 169, 254));
    const LOOPBACK: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    /// The resolver seam provider_probe.rs reads (debug builds), keyed by data directory: a name
    /// listed twice answers its first entry once, the second from then on.
    fn resolve(dir: &Path, answers: &[(&str, Vec<std::net::IpAddr>)]) {
        crate::provider_routes::hooks::DISCOVER_RESOLVER
            .lock()
            .unwrap()
            .push((
                dir.to_path_buf(),
                answers
                    .iter()
                    .map(|(h, ips)| ((*h).to_owned(), ips.clone()))
                    .collect(),
            ));
    }

    fn answers_left(dir: &Path, name: &str) -> usize {
        crate::provider_routes::hooks::DISCOVER_RESOLVER
            .lock()
            .unwrap()
            .iter()
            .find(|(d, _)| d == dir)
            .map_or(0, |(_, e)| e.iter().filter(|(h, _)| h == name).count())
    }

    /// The turn as chat_provider.rs `setup` runs it: the row's client, then a chat request with it.
    async fn chat(dir: &Path, url: &str) -> Result<u16, &'static str> {
        chat_as(dir, url, true).await
    }

    /// [`chat`] for an admin's (`admin`) or a member's turn (noevia-rs#969: the refusal texts each is told).
    async fn chat_as(dir: &Path, url: &str, admin: bool) -> Result<u16, &'static str> {
        let client = row_client(Some(dir), url, admin).await?;
        let answer = client
            .post(url)
            .header("content-type", "application/json")
            .body(r#"{"model":"qa-model","messages":[]}"#)
            .send()
            .await
            .map_err(|_| "sent, no answer")?;
        Ok(answer.status().as_u16())
    }

    fn port(base: &str) -> &str {
        base.rsplit(':').next().unwrap()
    }

    /// noevia-rs#953: a row whose address is (or resolves to) link-local or cloud metadata gets no
    /// chat request, whoever stored it: the client is told why and the stub sees no connection. A
    /// name with one checked-good and one metadata answer is refused whole.
    #[tokio::test]
    async fn a_row_at_a_metadata_address_gets_no_chat_request() {
        let (base, hits) = stub(OK.into()).await;
        let port = port(&base);
        let dir = tempfile::tempdir().unwrap();
        resolve(
            dir.path(),
            &[
                ("qa-metadata.test", vec![METADATA]),
                ("qa-mixed.test", vec![LOOPBACK, METADATA]),
                ("qa-linklocal.test", vec!["fe80::1".parse().unwrap()]),
                ("qa-nowhere.test", vec![]),
            ],
        );
        for url in [
            format!("http://qa-metadata.test:{port}/v1/chat/completions"),
            format!("http://qa-mixed.test:{port}/v1/chat/completions"),
            format!("http://qa-linklocal.test:{port}/v1/chat/completions"),
            format!("http://169.254.169.254:{port}/v1/chat/completions"),
            format!("http://[fe80::1]:{port}/v1/chat/completions"),
            format!("http://[::ffff:169.254.169.254]:{port}/v1/chat/completions"),
            format!("http://[64:ff9b::a9fe:a9fe]:{port}/v1/chat/completions"),
        ] {
            assert_eq!(
                chat(dir.path(), &url).await,
                Err(ADDRESS_NOT_ALLOWED_TEXT),
                "{url}"
            );
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0, "a refused row was sent to");
        // A name that resolves to nothing is refused with its own text, nothing sent.
        assert_eq!(
            chat(
                dir.path(),
                &format!("http://qa-nowhere.test:{port}/v1/chat/completions")
            )
            .await,
            Err(ADDRESS_UNRESOLVED_TEXT)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    /// noevia-rs#969 (rs#961 review): a member's turn is told one text whether the row's name resolves to an
    /// address not allowed or to nothing; an admin's keeps the two texts. Nothing is sent either way.
    #[tokio::test]
    async fn a_member_is_told_one_text_for_both_address_refusals() {
        let (base, hits) = stub(OK.into()).await;
        let port = port(&base);
        let dir = tempfile::tempdir().unwrap();
        resolve(
            dir.path(),
            &[
                ("qa-metadata.test", vec![METADATA]),
                ("qa-metadata.test", vec![METADATA]),
                ("qa-nowhere.test", vec![]),
                ("qa-nowhere.test", vec![]),
            ],
        );
        let metadata = format!("http://qa-metadata.test:{port}/v1/chat/completions");
        let nowhere = format!("http://qa-nowhere.test:{port}/v1/chat/completions");
        let literal = format!("http://169.254.169.254:{port}/v1/chat/completions");
        for url in [&metadata, &nowhere, &literal] {
            assert_eq!(
                chat_as(dir.path(), url, false).await,
                Err(ADDRESS_UNREACHABLE_TEXT),
                "member: {url}"
            );
        }
        assert_eq!(
            chat_as(dir.path(), &metadata, true).await,
            Err(ADDRESS_NOT_ALLOWED_TEXT)
        );
        assert_eq!(
            chat_as(dir.path(), &nowhere, true).await,
            Err(ADDRESS_UNRESOLVED_TEXT)
        );
        assert_eq!(
            chat_as(dir.path(), &literal, true).await,
            Err(ADDRESS_NOT_ALLOWED_TEXT)
        );
        assert_ne!(ADDRESS_UNREACHABLE_TEXT, ADDRESS_NOT_ALLOWED_TEXT);
        assert_ne!(ADDRESS_UNREACHABLE_TEXT, ADDRESS_UNRESOLVED_TEXT);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "a refused row was sent to");
    }

    /// noevia-rs#953: a rebinding name is looked up once per turn; the turn's requests all go to the
    /// address that was checked, never to what a later lookup would answer.
    #[tokio::test]
    async fn a_rebinding_row_name_is_pinned_to_its_checked_address() {
        let (base, hits) = stub(OK.into()).await;
        let port = port(&base);
        let dir = tempfile::tempdir().unwrap();
        let name = "qa-rebind.test";
        resolve(
            dir.path(),
            &[(name, vec![LOOPBACK]), (name, vec![METADATA])],
        );
        let url = format!("http://{name}:{port}/v1/chat/completions");
        let client = row_client(Some(dir.path()), &url, true).await.unwrap();
        for n in 1..=2 {
            let answer = client
                .post(&url)
                .header("content-type", "application/json")
                .body(r#"{"model":"qa-model","messages":[]}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status().as_u16(), 200);
            assert_eq!(hits.load(Ordering::SeqCst), n);
        }
        // Exactly one lookup: the rebinding answer is still waiting, never asked.
        assert_eq!(answers_left(dir.path(), name), 1);
        // The pinned client answers no other name (a request elsewhere is not sent).
        let other = format!("http://qa-other.test:{port}/v1/chat/completions");
        assert!(client.post(&other).send().await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    /// Existing behaviour kept: a loopback or private row (an admin's local engine) still gets its
    /// chat, and the row's client follows no redirect.
    #[tokio::test]
    async fn a_local_row_still_gets_its_chat_and_no_redirect_is_followed() {
        let (base, hits) = stub(OK.into()).await;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            chat(dir.path(), &format!("{base}/v1/chat/completions")).await,
            Ok(200)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let (elsewhere, elsewhere_hits) = stub(OK.into()).await;
        let (moved, _) = stub(format!(
            "HTTP/1.1 307 Moved\r\nlocation: {elsewhere}/v1/chat/completions\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert_eq!(
            chat(dir.path(), &format!("{moved}/v1/chat/completions")).await,
            Ok(307)
        );
        assert_eq!(elsewhere_hits.load(Ordering::SeqCst), 0);
    }
}

// ---- #844 PR-B: external rows and cloud routes behind the egress gate --------------------------------------------

const EGRESS: &str = r#","egress":{"routeCloud":false,"hybridUngranted":false,"privateStripped":false,"privateTools":[],"publicTools":[]}"#;
const CLOUD: &str = r#","egress":{"routeCloud":true,"hybridUngranted":true,"privateStripped":true,"privateTools":[],"publicTools":[]}"#;

fn gated<'a>(user: Option<&'a User>, row: Option<&'a JValue>, cloud: Option<&'a str>) -> Facts<'a> {
    let mut f = facts(user, row, "https://qa-provider.example");
    f.egress_offered = true;
    f.cloud_provider = cloud;
    f
}

/// #844 must-fail-before 7: a cloud route's frame is cut only for the account's current routing cloud provider; any
/// other row (or none read) is refused before a byte goes out, and the gate's projection forces it external.
#[test]
fn cloud_row_mismatch_refused_at_cut() {
    let u = member();
    let r = row(&own_row("", "https://qa-provider.example/v1", ""));
    let p = frame(&format!("{HOSTED}{CLOUD}"));
    assert_eq!(
        plan(&p, &gated(Some(&u), Some(&r), Some("qa-other"))),
        Plan::Refuse(CLOUD_ROW)
    );
    assert_eq!(
        plan(&p, &gated(Some(&u), Some(&r), None)),
        Plan::Refuse(CLOUD_ROW)
    );
    assert_eq!(
        plan(&p, &gated(Some(&u), Some(&r), Some(""))),
        Plan::Refuse(CLOUD_ROW)
    );
    let Plan::Egress { cut, external } = plan(&p, &gated(Some(&u), Some(&r), Some("qa-provider")))
    else {
        panic!("not cut for the gate")
    };
    assert!(external);
    assert_eq!(cut.target.url, URL);
    // Without the switch the same frame never runs.
    assert_eq!(
        plan(
            &p,
            &facts(Some(&u), Some(&r), "https://qa-provider.example")
        ),
        Plan::Refuse(EGRESS_OFF)
    );
    // The row is a plain one; the gate reads it as external (chat.cjs `{ ...routeTarget.row, external: true }`).
    assert!(!external_row(&r));
    assert!(egress_provider(&r, true).external);
    assert!(!egress_provider(&r, false).external);
}

/// #844 R2 (noevia-rs#901): a frame that names no cloud route for the account's routing cloud provider is refused at
/// the cut (fail closed: no cloud hold would apply); with any other routing cloud provider, or none, it is cut as before.
#[test]
fn no_cloud_route_for_the_routing_cloud_row_is_refused() {
    let u = member();
    let ext = row(&own_row(
        "",
        "https://qa-provider.example/v1",
        r#","external":true"#,
    ));
    let p = frame(&format!("{HOSTED}{EGRESS}"));
    assert_eq!(
        plan(&p, &gated(Some(&u), Some(&ext), Some("qa-provider"))),
        Plan::Refuse(CLOUD_ROUTE_DENIED)
    );
    // A plain row the account routes to the cloud: refused the same way, before the row check.
    let plain = row(&own_row("", "https://qa-provider.example/v1", ""));
    assert_eq!(
        plan(&p, &gated(Some(&u), Some(&plain), Some("qa-provider"))),
        Plan::Refuse(CLOUD_ROUTE_DENIED)
    );
    for other in [None, Some(""), Some("qa-other")] {
        assert!(
            matches!(
                plan(&p, &gated(Some(&u), Some(&ext), other)),
                Plan::Egress { external: true, .. }
            ),
            "{other:?}"
        );
    }
    // The cloud route's own frame for that row is still cut.
    assert!(matches!(
        plan(
            &frame(&format!("{HOSTED}{CLOUD}")),
            &gated(Some(&u), Some(&ext), Some("qa-provider"))
        ),
        Plan::Egress { external: true, .. }
    ));
}

/// #844 PR-B (a): an external row is cut for the gate only with egress facts; facts for a row that is neither external
/// nor a cloud route's, or for the default row, are refused.
#[test]
fn egress_facts_are_cut_only_when_they_agree_with_the_row() {
    let u = member();
    let ext = row(&own_row(
        "",
        "https://qa-provider.example/v1",
        r#","external":true"#,
    ));
    let plain = row(&own_row("", "https://qa-provider.example/v1", ""));
    let with_facts = frame(&format!("{HOSTED}{EGRESS}"));
    assert!(matches!(
        plan(&with_facts, &gated(Some(&u), Some(&ext), None)),
        Plan::Egress { external: true, .. }
    ));
    assert_eq!(
        plan(&frame(HOSTED), &gated(Some(&u), Some(&ext), None)),
        Plan::Refuse(NO_EGRESS)
    );
    // Without the switch an external row stays core's, as before.
    assert_eq!(
        plan(
            &frame(HOSTED),
            &facts(Some(&u), Some(&ext), "https://qa-provider.example")
        ),
        Plan::Refuse(EXTERNAL)
    );
    assert_eq!(
        plan(&with_facts, &gated(Some(&u), Some(&plain), None)),
        Plan::Refuse(EGRESS_MISMATCH)
    );
    assert!(matches!(
        plan(&frame(HOSTED), &gated(Some(&u), Some(&plain), None)),
        Plan::Provider(_)
    ));
    let mut default_row = frame(&format!("{HOSTED}{EGRESS}"));
    default_row.provider.id = "default".into();
    assert_eq!(
        plan(&default_row, &gated(Some(&u), Some(&ext), None)),
        Plan::Refuse(EGRESS_DEFAULT)
    );
    // The cut's other checks still hold for a gated row.
    let mut moved = frame(&format!("{HOSTED}{EGRESS}"));
    moved.upstream_url = "https://elsewhere.example/v1/chat/completions".into();
    assert_eq!(
        plan(&moved, &gated(Some(&u), Some(&ext), None)),
        Plan::Refuse(ADDRESS)
    );
}

/// #844 must-fail-before 8: an external row's key is read only through chat_row_key: its own bound key opens, the same
/// ciphertext copied to another external row sends no bearer, and the gate's projection of the row carries no key.
#[test]
fn external_key_only_via_chat_row_key() {
    let dir = tempfile::tempdir().unwrap();
    let k = keys();
    let base = "https://qa-provider.example/v1";
    let mine = bound(&k, Some(USER), "qa-provider", "sk-qa-external-bound");
    write_rows(
        dir.path(),
        false,
        &[
            own_row(&mine, base, r#","external":true"#),
            row_with("qa-moved", &mine, base, r#","external":true"#),
        ]
        .join(","),
    );
    let script = Script::member();
    let rows = front_rows(&script, dir.path(), Some(keys()));
    assert_eq!(
        rows.key("qa-provider").as_deref().map(String::as_str),
        Some("sk-qa-external-bound")
    );
    assert_eq!(
        rows.key("qa-moved"),
        None,
        "a copied bound key opens nowhere else"
    );
    for id in ["qa-provider", "qa-moved"] {
        let r = row_of(dir.path(), USER, id, "default", true).unwrap();
        assert!(external_row(&r));
        let p = egress_provider(&r, false);
        for field in [&p.base_url, &p.label] {
            let text = String::from_utf16_lossy(field);
            assert!(!text.contains("sk-qa") && !text.contains("enc:"), "{text}");
        }
        assert_eq!(String::from_utf16_lossy(&p.label), "QA provider");
    }
}

/// #844 PR-B: the storage projection the gate reads carries the kind, the root and the address without user
/// information, and nothing else (no credential field exists).
#[test]
fn the_storage_projection_drops_user_information() {
    let s = server_storage_reads::owner_secret::EgressStorage {
        kind: "nextcloud".into(),
        corpus_root: "Cowork/Diary".into(),
        base_url: "https://qa:secret@qa-files.example/remote.php/dav/files/qa".into(),
    };
    let p = egress_storage(&s);
    assert_eq!(
        String::from_utf16_lossy(&p.base_url),
        "https://qa-files.example/remote.php/dav/files/qa"
    );
    assert_eq!(String::from_utf16_lossy(&p.corpus_root), "Cowork/Diary");
    assert_eq!(
        p.kind.map(|k| String::from_utf16_lossy(&k)),
        Some("nextcloud".into())
    );
}

/// #922 F3: an account routing setting that cannot be read is an error, never "unset", so R2 cannot be skipped (the
/// egress frame is then refused in `setup`); a missing setting is unset and a stored one is read.
#[test]
fn unreadable_routing_setting_is_not_unset() {
    let dir = tempfile::tempdir().unwrap();
    let user_dir = dir.path().join("users").join(USER);
    std::fs::create_dir_all(&user_dir).unwrap();
    let file = user_dir.join(server_routing_mode::FILE);
    // The setting is a directory: the store cannot read it.
    std::fs::create_dir(&file).unwrap();
    let got = format!("{:?}", routing_cloud_provider(dir.path(), USER));
    assert!(
        got.starts_with("Err("),
        "an unreadable setting read as {got}"
    );
    // No data folder at all.
    let gone = dir.path().join("qa-missing");
    let got = format!("{:?}", routing_cloud_provider(&gone, USER));
    assert!(
        got.starts_with("Err("),
        "a missing data folder read as {got}"
    );
    std::fs::remove_dir(&file).unwrap();
    assert_eq!(
        format!("{:?}", routing_cloud_provider(dir.path(), USER)),
        "Ok(None)"
    );
    std::fs::write(
        &file,
        r#"{"mode":"cloud","cloud":{"providerId":"qa-provider"}}"#,
    )
    .unwrap();
    assert_eq!(
        format!("{:?}", routing_cloud_provider(dir.path(), USER)),
        r#"Ok(Some("qa-provider"))"#
    );
}

/// noevia-rs#937 (review finding 3): a routing setting locked for writing is read once more; busy twice, the read
/// still fails (the turn is refused, #922 F3); any other fault is not retried.
#[test]
fn a_busy_routing_setting_is_read_once_more() {
    use server_routing_mode::storage::Fault;
    let pause = std::time::Duration::from_millis(1);
    let mut reads = 0;
    let got = once_more_if_busy(
        || {
            reads += 1;
            if reads == 1 {
                Err(Fault::Busy)
            } else {
                Ok(Some("qa-provider".to_string()))
            }
        },
        pause,
    );
    assert_eq!(
        format!("{got:?}"),
        r#"Ok(Some("qa-provider"))"#,
        "busy, then read"
    );
    assert_eq!(reads, 2);
    let mut reads = 0;
    let got = once_more_if_busy(
        || -> Result<Option<String>, Fault> {
            reads += 1;
            Err(Fault::Busy)
        },
        pause,
    );
    assert_eq!(
        format!("{got:?}"),
        "Err(Busy)",
        "busy twice still fails closed"
    );
    assert_eq!(reads, 2, "only one retry");
    let mut reads = 0;
    let got = once_more_if_busy(
        || -> Result<Option<String>, Fault> {
            reads += 1;
            Err(Fault::Unavailable)
        },
        pause,
    );
    assert_eq!(format!("{got:?}"), "Err(Unavailable)");
    assert_eq!(reads, 1, "only a busy answer is retried");
}
