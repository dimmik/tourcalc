//! Tourcalc as a Cloudflare Worker.
//!
//! The Worker hands every request it gets - the API, the text pages - to one Durable Object,
//! and the object is the server: the same axum router `tc-server` builds (`api::routes`,
//! `text::routes`), over a store of its own ([`tours`]). The client's files never reach here:
//! Cloudflare serves them as static assets (`wrangler.toml`).
//!
//! Where the tours are, as with the server's GitHub store (`rust/github-store.md`):
//! - **the repository is the truth**: a branch of its own (`GITHUB_BRANCH`) in `GITHUB_REPO`,
//!   every file sealed with `STORE_KEY`, laid out as the server lays it out (`t/`, `v/`);
//! - **the object's SQLite is the cache**, and the list of what is not written yet: a request's
//!   changes are in SQLite before its answer goes, and the object's alarm writes them to the
//!   branch 30 s later, everything waiting in one commit - or, when that is a lot (a seed, a
//!   move), in commits of [`COMMIT_BYTES`] one after another;
//! - **memory holds the index** - every tour and version as a stub - and the tours last used,
//!   up to a ceiling ([`tours::MEMORY_BYTES`]): never the versions, which are most of it;
//! - an object with nothing in its storage starts from the branch, read as one archive as it
//!   downloads ([`unpack`]);
//! - **subscriptions to push** are rows in the same SQLite and the file `s` in the branch, as
//!   the server's GitHub store keeps them; notifications go out with `fetch` ([`push`]).
//!
//! What `tc-server`'s `main` puts around the router, the Worker does as well: the cache headers,
//! `x-tourcalc-version` and CORS are the same code (`tc_server::layers`); a text browser asking
//! for one of the app's pages is sent to the text pages here, before the object; and a panic,
//! which on this target cannot be caught and leaves its request with no answer, is a 504 after
//! [`ANSWER_WITHIN`] (the object itself is made again for the next request).
//!
//! On the beta Worker only (`TEST_ROUTES`): `POST /seed` (with the master key) adds tours from a seed file - the format `tc-server
//! import` reads. `POST /crash` (with the master key) drops the object as a failure would - how
//! a restart between a save and its commit is tried.

mod push;
mod tours;
mod unpack;

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use tc_core::Tour;
use tc_server::github::seal::Keys;
use tc_server::store::TourStore;
use tours::{Tours, Written};
use tower::ServiceExt;
use worker::wasm_bindgen::JsValue;
use worker::*;

/// How long the object has to answer. A panic cannot be caught here (`panic = "abort"`, as
/// on every wasm build with a stable compiler): the instance is made again for the next
/// request, but the request it happened in is never answered, and a browser waits minutes for
/// it. The slowest legitimate answer is the first one from an object starting from the branch
/// - 4.6 s with more than prod has (`cloudflare/README.md`).
const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    // The app's own pages come here (`run_worker_first`) only to be looked at: a text browser
    // is sent to the text pages, which is what `main` does, and anybody else gets the app.
    let path = req.path();
    if is_an_app_page(&path) {
        if let Some(target) = text_browser_target(&req, &env, &path) {
            let mut to = req.url()?;
            to.set_path(&target);
            to.set_query(None);
            // Temporary: whether a reader wants the text pages is not something to write
            // into their cache for good.
            return Response::redirect_with_status(to, 307);
        }
        return env.assets("ASSETS")?.fetch_request(req).await;
    }

    // One object, one server: the one place the tours are, and the one writer. Another name
    // (`STORE_OBJECT`) is an object with nothing in it - how a start from the branch is tried.
    // `tours` since the store moved to SQL (the object before, `server`, kept them as
    // key-value pairs; its branch has them all, and the new one starts from it).
    let name = env.var("STORE_OBJECT").map(|v| v.to_string()).unwrap_or_else(|_| "tours".into());
    let stub = env.durable_object("STORE")?.id_from_name(&name)?.get_stub()?;
    let answer = std::pin::pin!(stub.fetch_with_request(req));
    let limit = std::pin::pin!(Delay::from(ANSWER_WITHIN));
    match futures_util::future::select(answer, limit).await {
        futures_util::future::Either::Left((answer, _)) => answer,
        futures_util::future::Either::Right(_) => {
            console_error!("no answer from the object in {} s: {path}", ANSWER_WITHIN.as_secs());
            Response::error("The server did not answer in time", 504)
        }
    }
}

/// The app's pages - what `run_worker_first` routes here besides the server's own paths.
fn is_an_app_page(path: &str) -> bool {
    path == "/" || path == "/tourlist" || path.starts_with("/tour/") || path.starts_with("/goto/")
}

/// Where a text browser asking for this page goes, if it is one: `main`'s rule
/// (`TextBrowserRedirectEnabled`, `TextBrowserAgents`, with the same defaults).
fn text_browser_target(req: &Request, env: &Env, path: &str) -> Option<String> {
    let setting = |name: &str| env.var(name).ok().map(|v| v.to_string());
    if setting("TextBrowserRedirectEnabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return None;
    }
    let agents = tc_server::text::redirect::parse_agents(&setting("TextBrowserAgents").unwrap_or_else(|| "lynx;w3m;links".into()));
    let ua = req.headers().get("User-Agent").ok().flatten().unwrap_or_default();
    tc_server::text::redirect::target_for(&req.method().to_string(), path, &ua, &agents)
}

fn fail(e: impl std::fmt::Display) -> Error {
    Error::RustError(e.to_string())
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Changes wait this long and go in one commit - the server's `GitHubFlushSeconds`.
const WRITE_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
/// What one commit carries at most, sealed: a seed or a move is thousands of files, and one
/// request to GitHub with all of them would be tens of MB - in memory twice over, as the
/// files and as the request. The rest goes in the next commit, [`NEXT_BATCH_AFTER`] later.
const COMMIT_BYTES: usize = 4 << 20;
/// Between commits of a long write: GitHub allows 80 requests that make something a minute,
/// and a commit is three.
const NEXT_BATCH_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// The running server: the router, and the store it reads and writes.
struct App {
    router: axum::Router,
    tours: Tours,
}

/// What waits to be written, by path in the branch: the tour to write there (`Some(id)`) or
/// nothing (`None` - a removal), and a counter, so that a change made while its commit was on
/// its way is not taken as written.
type Pending = BTreeMap<String, (Option<String>, u64)>;

#[durable_object]
pub struct Store {
    state: State,
    env: Env,
    app: std::cell::RefCell<Option<Arc<App>>>,
}

impl DurableObject for Store {
    fn new(state: State, env: Env) -> Self {
        Store { state, env, app: std::cell::RefCell::new(None) }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        // The test routes, only where `TEST_ROUTES` opens them (the beta): on prod a seed
        // could write over real tours, and a crash is a restart anybody with the key can cause.
        let test_route = req.method() == Method::Post && matches!(req.path().as_str(), "/seed" | "/crash");
        if test_route && self.var("TEST_ROUTES").as_deref() != Some("on") {
            return Response::error("Not Found", 404);
        }
        let app = self.app().await?;
        if req.path() == "/seed" && req.method() == Method::Post {
            return self.seed(&app, &mut req).await;
        }
        if req.path() == "/crash" && req.method() == Method::Post {
            return self.crash(&req);
        }
        let request = to_axum(&mut req).await?;
        let answer = app.router.clone().oneshot(request).await.map_err(fail)?;
        // Listed for the branch before the answer goes - the tours are in SQLite already.
        self.keep(&app).await?;
        from_axum(answer).await
    }

    /// The commit: what waits, in one - or as much as [`COMMIT_BYTES`] allows, and the rest
    /// soon after.
    async fn alarm(&self) -> Result<Response> {
        let app = self.app().await?;
        // Changed since the last answer: notifications run after it, and remove the
        // subscriptions the push services say are gone.
        self.keep(&app).await?;
        let pending = self.pending().await;
        if pending.is_empty() {
            return Response::ok("nothing waits");
        }
        let storage = self.state.storage();
        let outcome = self.commit(&app, &pending).await;
        let written = app.tours.written().clone();
        // The storage first, the help page's fields after: `written` is a std mutex, and one
        // held across an `await` is one another event could ask for meanwhile - which on wasm
        // is a panic, not a wait. (Input gates hold events back during storage calls today;
        // nothing here should depend on that.)
        match outcome {
            Ok((head, done)) => {
                // Only what was written: a change made meanwhile has a newer counter and waits.
                let mut now = self.pending().await;
                now.retain(|path, (_, n)| !(done.contains(path) && pending.get(path).map(|(_, m)| m) == Some(n)));
                storage.put("pending", &now).await?;
                let at = tc_server::api::chrono_lite::Utc::from(tc_server::clock::now()).to_string();
                storage.put("head", &head).await?;
                storage.put("last-written", &at).await?;
                storage.delete("last-error").await?;
                let mut next = None;
                if !now.is_empty() {
                    // Left over from a long write: next soon. Changed meanwhile: as usual.
                    let after = if done.len() < pending.len() { NEXT_BATCH_AFTER } else { WRITE_AFTER };
                    storage.set_alarm(after).await?;
                    next = Some(Date::now().as_millis() as f64 + after.as_millis() as f64);
                }
                let mut w = locked(&written);
                w.pending = now.len();
                w.head = Some(head);
                w.last_written = Some(at);
                w.last_error = None;
                w.next_write_at = next;
            }
            Err(e) => {
                let message = e.to_string();
                storage.put("last-error", &message).await?;
                storage.set_alarm(WRITE_AFTER).await?;
                let mut w = locked(&written);
                w.last_error = Some(message);
                w.next_write_at = Some(Date::now().as_millis() as f64 + WRITE_AFTER.as_millis() as f64);
            }
        }
        Response::ok("done")
    }
}

impl Store {
    /// The server, made on the first request after the object woke: the index read from
    /// SQLite - or, when the object has not been filled yet, every tour from the branch.
    async fn app(&self) -> Result<Arc<App>> {
        if let Some(app) = self.app.borrow().as_ref() {
            return Ok(app.clone());
        }
        let began = Date::now().as_millis();
        let storage = self.state.storage();
        let written = Arc::new(Mutex::new(Written {
            pending: self.pending().await.len(),
            last_written: storage.get("last-written").await.ok().flatten(),
            head: storage.get("head").await.ok().flatten(),
            last_error: storage.get("last-error").await.ok().flatten(),
            next_write_at: storage.get_alarm().await.ok().flatten().map(|t| t as f64),
            started: None,
        }));
        let repo = format!("{}@{}", self.var("GITHUB_REPO").unwrap_or_default(), self.var("GITHUB_BRANCH").unwrap_or_default());
        let filled: bool = storage.get("filled").await.ok().flatten().unwrap_or(false);
        let tours = Tours::open(storage.sql(), self.keys()?, written.clone(), repo)?;
        let how = if filled {
            "its own storage"
        } else {
            // Nothing here, or a start from the branch that did not finish: from the branch,
            // all of it - and what came from it is written already: its head is noted.
            tours.clear()?;
            let head = self.from_branch(&tours).await?;
            if let Some(head) = &head {
                storage.put("head", head).await?;
            }
            locked(&written).head = head;
            storage.put("filled", true).await?;
            "the branch"
        };
        // The time only for a start from the branch: a Worker's clock stands still between
        // two waits for I/O, and SQL here is synchronous - read from SQLite, it says 0 ms.
        let c = tours.counts();
        let took = if filled { String::new() } else { format!(" in {} ms", Date::now().as_millis() - began) };
        locked(&written).started = Some(format!("from {how}: {} tours, {} versions{took}", c.0, c.1));

        let state = self.server_state(&tours)?;
        let router = axum::Router::new()
            .merge(tc_server::api::routes(state.clone()))
            .merge(tc_server::text::routes().with_state(state))
            .route("/service-worker.js", axum::routing::get(tc_server::retire_the_old_service_worker));
        let router = tc_server::layers::around(router, &self.var("BUILD_TYPE").unwrap_or_else(|| "cloudflare".into()));
        let app = Arc::new(App { router, tours });
        *self.app.borrow_mut() = Some(app.clone());
        Ok(app)
    }

    fn var(&self, name: &str) -> Option<String> {
        self.env
            .secret(name)
            .map(|s| s.to_string())
            .or_else(|_| self.env.var(name).map(|v| v.to_string()))
            .ok()
            .filter(|v| !v.trim().is_empty())
    }

    fn keys(&self) -> Result<Keys> {
        Keys::from_setting(&self.var("STORE_KEY").ok_or_else(|| fail("STORE_KEY is not set"))?).map_err(|e| fail(e.0))
    }

    /// What `main` puts together from the environment, from the Worker's variables and
    /// secrets instead.
    fn server_state(&self, tours: &Tours) -> Result<tc_server::state::Shared> {
        let mut cfg = tc_server::config::Config::from_env();
        let flag = |name: &str, default: bool| self.var(name).and_then(|v| v.trim().parse().ok()).unwrap_or(default);
        cfg.master_key = self.var("MasterKey").ok_or_else(|| fail("MasterKey is not set"))?;
        cfg.private_key_b64 = self.var("AuthPrivateECDSAKey").ok_or_else(|| fail("AuthPrivateECDSAKey is not set"))?;
        cfg.build_type = self.var("BUILD_TYPE").unwrap_or_else(|| "cloudflare".into());
        cfg.build_id = self.var("BUILD_ID").unwrap_or_else(|| "dev".into());
        cfg.build_commit = self.var("BUILD_COMMIT").unwrap_or_default();
        cfg.versioning = flag("TourVersioning", true);
        cfg.menu_versioning = flag("TourMenuVersioning", false);
        cfg.version_editable = flag("TourVersionEditable", false);
        let signer = tc_server::auth::Signer_::from_base64(&cfg.private_key_b64).map_err(fail)?;
        // The same settings as the server's; without both keys, silence - as there.
        let push: Box<dyn tc_server::push::Notifier> = match tc_server::push::WebPush::new(
            &self.var("PushNotificationPublicKey").unwrap_or_default(),
            &self.var("PushNotificationPrivateKey").unwrap_or_default(),
            &self.var("PushNotificationMailto").unwrap_or_default(),
        ) {
            Some(real) => Box::new(push::FetchPush(real)),
            None => Box::new(tc_server::push::Silent),
        };
        Ok(Arc::new(tc_server::state::AppState {
            store: Box::new(tours.clone()),
            subscriptions: Box::new(tours.clone()),
            push,
            signer,
            master_key: cfg.master_key.clone(),
            token_valid_minutes: cfg.token_valid_minutes,
            started: tc_server::clock::now(),
            versioning: cfg.versioning,
            version_editable: cfg.version_editable,
            menu_versioning: cfg.menu_versioning,
            max_tours_per_code: cfg.max_tours_per_code,
            wakeup_code: cfg.wakeup_code.clone(),
            wakeup_pre_delay_min: cfg.wakeup_pre_delay_min,
            wakeup_post_delay_min: cfg.wakeup_post_delay_min,
            build_type: cfg.build_type.clone(),
            build_id: cfg.build_id.clone(),
            build_commit: cfg.build_commit.clone(),
            client_asset: self.var("CLIENT_ASSET"),
            wakeups: Default::default(),
            forgotten_subscriptions: Default::default(),
        }))
    }

    async fn pending(&self) -> Pending {
        self.state.storage().get::<Pending>("pending").await.ok().flatten().unwrap_or_default()
    }

    /// Lists what the last request changed for the branch, and sets the alarm that writes it.
    async fn keep(&self, app: &App) -> Result<()> {
        let changes = app.tours.drain_changed();
        if changes.is_empty() {
            return Ok(());
        }
        let storage = self.state.storage();
        let listed = async {
            let mut pending = self.pending().await;
            let mut counter: u64 = storage.get("counter").await.ok().flatten().unwrap_or(0);
            for (path, id) in changes.iter().cloned() {
                counter += 1;
                pending.insert(path, (id, counter));
            }
            storage.put("counter", counter).await?;
            storage.put("pending", &pending).await?;
            let mut next = None;
            if storage.get_alarm().await?.is_none() {
                storage.set_alarm(WRITE_AFTER).await?;
                next = Some(Date::now().as_millis() as f64 + WRITE_AFTER.as_millis() as f64);
            }
            Ok::<_, Error>((pending.len(), next))
        }
        .await;
        match listed {
            Ok((waiting, next)) => {
                // After the awaits, not across them (see `alarm`).
                let written = app.tours.written().clone();
                let mut w = locked(&written);
                w.pending = waiting;
                if next.is_some() {
                    w.next_write_at = next;
                }
                Ok(())
            }
            Err(e) => {
                // Not lost: the tours are in SQLite, but the branch would learn of them only at
                // their next change. Back on the list, for the next request or alarm to keep.
                app.tours.put_back(changes);
                Err(e)
            }
        }
    }

    /// The object dropped as a failure drops it - `ctx.abort()`, or a panic with `?panic`: what
    /// it holds in memory is gone, its storage and alarm stay, and the next request makes a new
    /// one. Only with the master key.
    fn crash(&self, req: &Request) -> Result<Response> {
        let key = req.headers().get("x-master-key")?.unwrap_or_default();
        if key.is_empty() || self.var("MasterKey").as_deref() != Some(key.as_str()) {
            return Response::error("no", 403);
        }
        // `?panic` - a panic in the Rust code, the failure this code would actually have.
        if req.url()?.query().is_some_and(|q| q.contains("panic")) {
            panic!("crash requested");
        }
        let ctx: &JsValue = self.state.as_raw().as_ref();
        let abort: worker::js_sys::Function = worker::js_sys::Reflect::get(ctx, &"abort".into())
            .map_err(|e| fail(format!("{e:?}")))?
            .into();
        // It throws: the request fails, as one in flight during a failure would.
        abort.call1(ctx, &"crash requested".into()).map_err(|e| fail(format!("{e:?}")))?;
        Response::ok("still here")
    }

    /// Tours from a seed file - a JSON array, as `tc-server import` reads - added or written
    /// over. Only with the master key. A big one goes in parts, a request each: the array is
    /// read whole.
    async fn seed(&self, app: &App, req: &mut Request) -> Result<Response> {
        let key = req.headers().get("x-master-key")?.unwrap_or_default();
        if key.is_empty() || self.var("MasterKey").as_deref() != Some(key.as_str()) {
            return Response::error("no", 403);
        }
        let values: Vec<serde_json::Value> = serde_json::from_str(&req.text().await?).map_err(fail)?;
        let mut seen = HashSet::new();
        let mut added = 0;
        for v in values {
            let Ok(tour) = Tour::from_json(&v.to_string()) else { continue };
            let id = tour.id.as_str().to_owned();
            // The first of a repeated id wins, as the server's own seed reading has it.
            if id.is_empty() || !seen.insert(id) {
                continue;
            }
            app.tours.store(tour).await;
            added += 1;
        }
        self.keep(app).await?;
        let c = app.tours.counts();
        Response::from_json(&serde_json::json!({ "stored": added, "tours": c.0, "versions": c.1 }))
    }

    // --- the branch -------------------------------------------------------------------------

    async fn github(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<(u16, serde_json::Value)> {
        let mut resp = self.github_raw(method, &format!("/repos/{}{path}", self.repo()?), body).await?;
        let status = resp.status_code();
        let json: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
        Ok((status, json))
    }

    async fn github_raw(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<Response> {
        let token = self.var("GITHUB_TOKEN").ok_or_else(|| fail("GITHUB_TOKEN is not set"))?;
        let headers = Headers::new();
        headers.set("Authorization", &format!("Bearer {}", token.trim()))?;
        headers.set("Accept", "application/vnd.github+json")?;
        headers.set("X-GitHub-Api-Version", "2022-11-28")?;
        headers.set("User-Agent", "tourcalc")?;
        let mut init = RequestInit::new();
        init.with_method(method).with_headers(headers);
        if let Some(b) = body {
            init.with_body(Some(JsValue::from_str(&b.to_string())));
        }
        Fetch::Request(Request::new_with_init(&format!("https://api.github.com{path}"), &init)?).send().await
    }

    fn repo(&self) -> Result<String> {
        self.var("GITHUB_REPO").ok_or_else(|| fail("GITHUB_REPO is not set"))
    }

    fn branch(&self) -> Result<String> {
        self.var("GITHUB_BRANCH").ok_or_else(|| fail("GITHUB_BRANCH is not set"))
    }

    /// A 2xx answer, or GitHub's status and message - never the token.
    async fn ok(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value> {
        let (status, json) = self.github(method, path, body).await?;
        if !(200..300).contains(&status) {
            let message = json.get("message").and_then(|m| m.as_str()).unwrap_or("");
            return Err(fail(format!("GitHub answered {status} to {path}: {message}")));
        }
        Ok(json)
    }

    fn sha(json: &serde_json::Value, pointer: &str) -> String {
        json.pointer(pointer).and_then(|s| s.as_str()).unwrap_or_default().to_owned()
    }

    /// The branch's head; a branch of its own made when it is not there yet - with nothing
    /// in it but a note, not from `master`: another store's files are not this one's.
    async fn head(&self) -> Result<String> {
        let branch = self.branch()?;
        let (status, r) = self.github(Method::Get, &format!("/git/ref/heads/{branch}"), None).await?;
        if status == 200 {
            return Ok(Self::sha(&r, "/object/sha"));
        }
        let note = "Tourcalc's tours, sealed - written by the Cloudflare Worker (cloudflare/worker \
                    in dimmik/tourcalc). Nothing here reads without the store key.\n";
        let tree = self
            .ok(Method::Post, "/git/trees", Some(serde_json::json!({ "tree": [{ "path": "README.md", "mode": "100644", "type": "blob", "content": note }] })))
            .await?;
        let commit = self
            .ok(Method::Post, "/git/commits", Some(serde_json::json!({ "message": "A store of its own", "tree": Self::sha(&tree, "/sha"), "parents": [] })))
            .await?;
        let sha = Self::sha(&commit, "/sha");
        self.ok(Method::Post, "/git/refs", Some(serde_json::json!({ "ref": format!("refs/heads/{branch}"), "sha": sha }))).await?;
        Ok(sha)
    }

    /// What waits as one commit - up to [`COMMIT_BYTES`] of it - on top of the branch's head:
    /// the head, its tree, a tree on top of it, the commit, the branch moved - five requests
    /// however many files. The branch moved by somebody else meanwhile: once more on top of
    /// where it is now. Answers the new head and the paths it wrote.
    async fn commit(&self, app: &App, pending: &Pending) -> Result<(String, HashSet<String>)> {
        let keys = self.keys()?;
        let mut entries = Vec::new();
        let mut done = HashSet::new();
        let mut bytes = 0;
        for (path, (id, _)) in pending {
            if bytes >= COMMIT_BYTES {
                break;
            }
            match id {
                Some(id) if id == tours::SUBSCRIPTIONS => {
                    let text = keys.seal(path, app.tours.subscriptions_json()?.as_bytes());
                    bytes += text.len();
                    entries.push(serde_json::json!({ "path": path, "mode": "100644", "type": "blob", "content": text }));
                }
                Some(id) => {
                    // Gone since (removed after the change was listed): its removal is listed too.
                    let Some(json) = app.tours.json_of(id) else {
                        done.insert(path.clone());
                        continue;
                    };
                    let text = keys.seal(path, json.as_bytes());
                    bytes += text.len();
                    entries.push(serde_json::json!({ "path": path, "mode": "100644", "type": "blob", "content": text }));
                }
                None => entries.push(serde_json::json!({ "path": path, "mode": "100644", "type": "blob", "sha": null })),
            }
            done.insert(path.clone());
        }
        let branch = self.branch()?;
        let mut last = String::new();
        for _ in 0..2 {
            let head = self.head().await?;
            if entries.is_empty() {
                return Ok((head, done));
            }
            let base = Self::sha(&self.ok(Method::Get, &format!("/git/commits/{head}"), None).await?, "/tree/sha");
            let (status, tree) =
                self.github(Method::Post, "/git/trees", Some(serde_json::json!({ "base_tree": base, "tree": entries }))).await?;
            if status == 422 {
                // A removal of a file the branch does not have: written without the removals.
                entries.retain(|e| e.get("sha").is_none());
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(fail(format!("GitHub answered {status} to a tree: {}", tree.get("message").and_then(|m| m.as_str()).unwrap_or(""))));
            }
            let message = format!("{} file(s)", entries.len());
            let commit = self
                .ok(Method::Post, "/git/commits", Some(serde_json::json!({ "message": message, "tree": Self::sha(&tree, "/sha"), "parents": [head] })))
                .await?;
            let sha = Self::sha(&commit, "/sha");
            let (status, r) =
                self.github(Method::Patch, &format!("/git/refs/heads/{branch}"), Some(serde_json::json!({ "sha": sha, "force": false }))).await?;
            if (200..300).contains(&status) {
                return Ok((sha, done));
            }
            last = format!("GitHub answered {status} to moving the branch: {}", r.get("message").and_then(|m| m.as_str()).unwrap_or(""));
        }
        Err(fail(last))
    }

    /// Every tour and version in the branch, into `tours`; the branch's head, or `None` when
    /// there is no branch yet. Read as one archive of that very commit - one request however
    /// many files, where a request a file would run into the Worker's limit of requests out
    /// (50 on the free plan) - and unpacked as it downloads.
    async fn from_branch(&self, tours: &Tours) -> Result<Option<String>> {
        let branch = self.branch()?;
        let (status, r) = self.github(Method::Get, &format!("/git/ref/heads/{branch}"), None).await?;
        if status != 200 {
            return Ok(None);
        }
        let head = Self::sha(&r, "/object/sha");
        let mut resp = self.github_raw(Method::Get, &format!("/repos/{}/tarball/{head}", self.repo()?), None).await?;
        if resp.status_code() != 200 {
            return Err(fail(format!("GitHub answered {} to the archive of {branch}", resp.status_code())));
        }
        let keys = self.keys()?;
        let mut read = 0;
        let mut unreadable = 0;
        let mut unpack = unpack::Unpack::default();
        let mut file = |path: &str, bytes: &[u8]| -> std::result::Result<(), String> {
            if path == tc_server::github::seal::SUBSCRIPTIONS {
                let text = String::from_utf8_lossy(bytes);
                // Unreadable (another key): left alone - the first new subscription writes it over.
                if let Some(json) = keys.open(path, &text).ok().and_then(|p| String::from_utf8(p).ok()) {
                    tours.load_subscriptions(&json).map_err(|e| e.to_string())?;
                }
                return Ok(());
            }
            if !(path.starts_with("t/") || path.starts_with("v/")) {
                return Ok(());
            }
            let text = String::from_utf8_lossy(bytes);
            let opened = keys.open(path, &text).ok().and_then(|p| String::from_utf8(p).ok());
            match opened.and_then(|json| Tour::from_json(&json).ok().map(|t| (t, json))) {
                Some((tour, json)) => {
                    tours.load_from_branch(tour, &json).map_err(|e| e.to_string())?;
                    read += 1;
                }
                None => unreadable += 1,
            }
            Ok(())
        };
        let mut stream = resp.stream()?;
        while let Some(chunk) = stream.next().await {
            unpack.feed(&chunk?, &mut file).map_err(fail)?;
        }
        if !unpack.finished() {
            return Err(fail(format!("the archive of {branch} ended early, after {} file(s)", unpack.files)));
        }
        if read == 0 && unreadable > 0 {
            return Err(fail(format!("STORE_KEY opens none of the {unreadable} file(s) in {branch}: not the key they were sealed with")));
        }
        Ok(Some(head))
    }
}

/// The Worker's request as the router takes it.
async fn to_axum(req: &mut Request) -> Result<http::Request<axum::body::Body>> {
    let url = req.url()?;
    let uri = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let mut builder = http::Request::builder().method(req.method().to_string().as_str()).uri(uri);
    for (name, value) in req.headers() {
        builder = builder.header(name, value);
    }
    let body = req.bytes().await.unwrap_or_default();
    builder.body(axum::body::Body::from(body)).map_err(fail)
}

/// The router's answer as the Worker gives it.
async fn from_axum(answer: http::Response<axum::body::Body>) -> Result<Response> {
    use http_body_util::BodyExt;
    let (parts, body) = answer.into_parts();
    let bytes = body.collect().await.map_err(fail)?.to_bytes();
    let headers = Headers::new();
    for (name, value) in parts.headers.iter() {
        if let Ok(v) = value.to_str() {
            headers.append(name.as_str(), v)?;
        }
    }
    Ok(Response::from_bytes(bytes.to_vec())?.with_status(parts.status.as_u16()).with_headers(headers))
}
