//! The tours, kept in the object's SQLite - the way the server's GitHub store keeps them on
//! disk (`tc-server/src/github/store.rs`), for the same reason: memory is small (128 MB an
//! isolate) and every save keeps a version, so versions are most of what there is (on prod,
//! 02.10.2026: 4406 versions of 111 tours, 54 MB of JSON).
//!
//! - **Memory holds the index**: every tour and version as a stub - what lists, counts and the
//!   versions screen read (`tc_server::github::store::stub`) - and the tours last used, whole,
//!   up to [`MEMORY_BYTES`]. A version is never kept whole: it is read once, when restored.
//! - **SQLite holds them whole**, a row each: the JSON and the stub beside it, so that a
//!   start reads only the stubs. SQL here is synchronous - which is what lets the server's
//!   synchronous-looking store trait read a tour that is not in memory.
//! - **What a request changed** is listed for the branch ([`Tours::drain_changed`]); the
//!   object turns it into its list of what waits and commits it (`lib.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tc_core::{Tour, TourId};
use tc_server::fields;
use tc_server::github::seal::Keys;
use tc_server::github::store::stub;
use tc_server::store::{Stale, TourStore};
use tc_server::subscriptions::{Subscription, SubscriptionStore};
use worker::{SqlStorage, SqlStorageValue};

/// Whole tours kept in memory, counted as twice their JSON (as the server's GitHub store
/// counts them): a quarter of the isolate's 128 MB, the rest for the index, requests and the
/// runtime.
pub const MEMORY_BYTES: usize = 32 << 20;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS tours (
    id TEXT PRIMARY KEY,
    ord INTEGER NOT NULL,
    stub TEXT NOT NULL,
    json TEXT NOT NULL
)";

/// Who is to be told about which tour - a row each, in the order they came. In the branch
/// they are one file, `s`, all of them, as the server's GitHub store keeps them.
const SUBSCRIPTIONS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS subscriptions (
    tour TEXT NOT NULL,
    url TEXT NOT NULL,
    p256dh TEXT NOT NULL,
    auth TEXT NOT NULL,
    PRIMARY KEY (tour, url)
)";

/// What stands for the subscriptions in the list of changes: not a tour's id - the commit
/// writes them all ([`Tours::subscriptions_json`]).
pub const SUBSCRIPTIONS: &str = "\u{1}subscriptions";

fn weight(json_len: usize) -> usize {
    json_len * 2
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct Meta {
    path: String,
    stub: Arc<Tour>,
}

struct Hot {
    tour: Arc<Tour>,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Inner {
    index: HashMap<TourId, Meta>,
    /// The order they came in - the order of the tour list before it is sorted.
    order: Vec<TourId>,
    hot: HashMap<TourId, Hot>,
    hot_bytes: usize,
    tick: u64,
    next_ord: i64,
    /// Changed since the object last looked: a path in the branch, and the tour to write
    /// there (`Some(id)`) or nothing (`None` - a removal). In order: a later change wins.
    changed: Vec<(String, Option<String>)>,
    evictions: u64,
    read_from_sql: u64,
}

/// Cheap to clone: every clone is the same store - the router holds one, the object another.
#[derive(Clone)]
pub struct Tours {
    core: Arc<Core>,
}

struct Core {
    sql: SqlStorage,
    keys: Keys,
    inner: Mutex<Inner>,
    written: Arc<Mutex<Written>>,
    repo: String,
}

/// What the help page says about the branch, kept by the object as it commits: the same
/// fields the server's GitHub store gives (`/api/Info/storage`).
#[derive(Default)]
pub struct Written {
    pub pending: usize,
    pub last_written: Option<String>,
    pub head: Option<String>,
    pub last_error: Option<String>,
    pub next_write_at: Option<f64>,
    /// How the object last started: from its own storage or from the branch, and how long.
    pub started: Option<String>,
}

impl Tours {
    /// The table made if it is not there, and the index read: the stubs only, in order.
    pub fn open(sql: SqlStorage, keys: Keys, written: Arc<Mutex<Written>>, repo: String) -> worker::Result<Tours> {
        sql.exec(SCHEMA, None)?;
        sql.exec(SUBSCRIPTIONS_SCHEMA, None)?;
        let tours = Tours { core: Arc::new(Core { sql, keys, inner: Mutex::new(Inner::default()), written, repo }) };
        {
            let mut i = locked(&tours.core.inner);
            let rows = tours.core.sql.exec("SELECT id, ord, stub FROM tours ORDER BY ord", None)?;
            for row in rows.raw() {
                let row = row?;
                let (Some(SqlStorageValue::String(id)), Some(ord), Some(SqlStorageValue::String(text))) =
                    (row.first(), row.get(1), row.get(2))
                else {
                    continue;
                };
                let ord = match ord {
                    SqlStorageValue::Integer(n) => *n,
                    SqlStorageValue::Float(f) => *f as i64,
                    _ => 0,
                };
                i.next_ord = i.next_ord.max(ord + 1);
                let Ok(s) = Tour::from_json(text) else { continue };
                let path = tours.path_of(&s);
                let id = TourId::new(id.clone());
                i.order.push(id.clone());
                i.index.insert(id, Meta { path, stub: Arc::new(s) });
            }
        }
        Ok(tours)
    }

    /// Where a tour or a version lives in the branch - as the server's GitHub store has it.
    pub fn path_of(&self, tour: &Tour) -> String {
        if fields::is_version(tour) {
            self.core.keys.version_path(&fields::str_of(tour, fields::VERSION_FOR), tour.id.as_str())
        } else {
            self.core.keys.tour_path(tour.id.as_str())
        }
    }

    /// A tour that came from the branch: kept, not listed as changed - the branch has it.
    pub fn load_from_branch(&self, tour: Tour, json: &str) -> worker::Result<()> {
        let mut i = locked(&self.core.inner);
        self.write(&mut i, tour, json, false)
    }

    /// Everything changed since the last call.
    pub fn drain_changed(&self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut locked(&self.core.inner).changed)
    }

    /// Changes taken by [`drain_changed`](Self::drain_changed) that could not be listed:
    /// before anything changed since, so that a later change still wins.
    pub fn put_back(&self, mut changes: Vec<(String, Option<String>)>) {
        let mut i = locked(&self.core.inner);
        changes.append(&mut i.changed);
        i.changed = changes;
    }

    /// A tour's JSON as it is kept - for the commit.
    pub fn json_of(&self, id: &str) -> Option<String> {
        self.core.sql
            .exec("SELECT json FROM tours WHERE id = ?", vec![SqlStorageValue::String(id.to_owned())])
            .ok()?
            .raw()
            .next()?
            .ok()?
            .into_iter()
            .next()
            .and_then(|v| match v {
                SqlStorageValue::String(s) => Some(s),
                _ => None,
            })
    }

    /// Tours and versions there are.
    pub fn counts(&self) -> (usize, usize) {
        let i = locked(&self.core.inner);
        let versions = i.index.values().filter(|m| fields::is_version(&m.stub)).count();
        (i.index.len() - versions, versions)
    }

    /// Nothing kept: before a start from the branch - one that did not finish may have left
    /// half of it.
    pub fn clear(&self) -> worker::Result<()> {
        self.core.sql.exec("DELETE FROM tours", None)?;
        self.core.sql.exec("DELETE FROM subscriptions", None)?;
        *locked(&self.core.inner) = Inner::default();
        Ok(())
    }

    /// Every subscription, as the branch's file `s` has them: tour → subscriptions.
    pub fn subscriptions_json(&self) -> worker::Result<String> {
        let mut all: std::collections::BTreeMap<String, Vec<Subscription>> = Default::default();
        for row in self.rows("SELECT tour, url, p256dh, auth FROM subscriptions ORDER BY rowid", vec![])? {
            if let [tour, url, p256dh, auth] = &row[..] {
                all.entry(tour.clone()).or_default().push(Subscription { url: url.clone(), p256dh: p256dh.clone(), auth: auth.clone() });
            }
        }
        serde_json::to_string(&all).map_err(|e| worker::Error::RustError(e.to_string()))
    }

    /// The branch's file `s`, opened: kept, not listed as changed.
    pub fn load_subscriptions(&self, json: &str) -> worker::Result<usize> {
        let all: HashMap<String, Vec<Subscription>> =
            serde_json::from_str(json).map_err(|e| worker::Error::RustError(format!("s: {e}")))?;
        let mut n = 0;
        for (tour, subs) in all {
            for sub in subs {
                self.put_subscription(&tour, &sub)?;
                n += 1;
            }
        }
        Ok(n)
    }

    fn put_subscription(&self, tour: &str, sub: &Subscription) -> worker::Result<()> {
        let s = |v: &str| SqlStorageValue::String(v.to_owned());
        self.core.sql.exec(
            "INSERT INTO subscriptions (tour, url, p256dh, auth) VALUES (?, ?, ?, ?)
             ON CONFLICT(tour, url) DO UPDATE SET p256dh = excluded.p256dh, auth = excluded.auth",
            vec![s(tour), s(&sub.url), s(&sub.p256dh), s(&sub.auth)],
        )?;
        Ok(())
    }

    fn subscriptions_changed(&self) {
        locked(&self.core.inner).changed.push((tc_server::github::seal::SUBSCRIPTIONS.to_owned(), Some(SUBSCRIPTIONS.to_owned())));
    }

    /// A query's rows, every column a string.
    fn rows(&self, query: &str, bindings: Vec<SqlStorageValue>) -> worker::Result<Vec<Vec<String>>> {
        let mut out = Vec::new();
        for row in self.core.sql.exec(query, bindings)?.raw() {
            out.push(
                row?.into_iter()
                    .map(|v| match v {
                        SqlStorageValue::String(s) => s,
                        SqlStorageValue::Integer(n) => n.to_string(),
                        _ => String::new(),
                    })
                    .collect(),
            );
        }
        Ok(out)
    }

    pub fn written(&self) -> &Arc<Mutex<Written>> {
        &self.core.written
    }

    /// `/api/Info/storage`: what the server's GitHub store says, and for an administrator
    /// what is in memory and in SQLite.
    fn status_of(&self, admin: bool) -> serde_json::Value {
        let w = locked(&self.core.written);
        let now = worker::Date::now().as_millis() as f64;
        let next = w.next_write_at.map(|at| ((at - now) / 1000.0).max(0.0).round() as u64);
        let mut s = serde_json::json!({
            "kind": "GitHub",
            "emulated": false,
            "pending": w.pending,
            "lastWritten": w.last_written,
            "nextWriteInSeconds": next,
            "lastError": w.last_error.as_ref().map(|m| serde_json::json!({ "message": m })),
        });
        if admin {
            let i = locked(&self.core.inner);
            let versions = i.index.values().filter(|m| fields::is_version(&m.stub)).count();
            s["repo"] = self.core.repo.clone().into();
            s["head"] = w.head.clone().into();
            s["host"] = "Cloudflare Durable Object".into();
            s["started"] = w.started.clone().into();
            s["tours"] = (i.index.len() - versions).into();
            s["versions"] = versions.into();
            s["inMemory"] = i.hot.len().into();
            s["memoryBytes"] = i.hot_bytes.into();
            s["memoryLimitBytes"] = MEMORY_BYTES.into();
            s["evictions"] = i.evictions.into();
            s["readFromSql"] = i.read_from_sql.into();
            s["sqlBytes"] = self.core.sql.database_size().into();
        }
        s
    }

    /// Writes a tour: its row, the index, memory - and, with `mark`, the list for the branch.
    fn write(&self, i: &mut Inner, tour: Tour, json: &str, mark: bool) -> worker::Result<()> {
        let s = stub(&tour);
        let stub_json = s.to_json().map_err(|e| worker::Error::RustError(e.to_string()))?;
        let path = self.path_of(&tour);
        let id = tour.id.clone();
        let ord = match i.index.contains_key(&id) {
            true => None,
            false => {
                i.next_ord += 1;
                Some(i.next_ord)
            }
        };
        self.core.sql.exec(
            "INSERT INTO tours (id, ord, stub, json) VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET stub = excluded.stub, json = excluded.json",
            vec![
                SqlStorageValue::String(id.as_str().to_owned()),
                SqlStorageValue::Integer(ord.unwrap_or(0)),
                SqlStorageValue::String(stub_json),
                SqlStorageValue::String(json.to_owned()),
            ],
        )?;
        if mark {
            // Moved - a version now said to be of another tour: the old file goes.
            if let Some(old) = i.index.get(&id).map(|m| m.path.clone()).filter(|p| *p != path) {
                i.changed.push((old, None));
            }
            i.changed.push((path.clone(), Some(id.as_str().to_owned())));
        }
        if ord.is_some() {
            i.order.push(id.clone());
        }
        let version = fields::is_version(&tour);
        i.index.insert(id.clone(), Meta { path, stub: Arc::new(s) });
        if let Some(old) = i.hot.remove(&id) {
            i.hot_bytes -= old.bytes;
        }
        if !version {
            i.tick += 1;
            let bytes = weight(json.len());
            i.hot_bytes += bytes;
            i.hot.insert(id, Hot { tour: Arc::new(tour), bytes, used: i.tick });
            evict(i);
        }
        Ok(())
    }

    /// Writes a tour; an error means neither its row nor memory changed. Callers that cannot
    /// say so (`store`) log it.
    fn put(&self, i: &mut Inner, tour: Tour) -> worker::Result<()> {
        let json = tour
            .to_json()
            .map_err(|e| worker::Error::RustError(format!("{} does not write as JSON: {e}", tour.id.as_str())))?;
        self.write(i, tour, &json, true)
    }

    /// A tour by id: from memory, or from its row - and then kept in memory, unless a version.
    fn load(&self, i: &mut Inner, id: &TourId) -> Option<Arc<Tour>> {
        i.tick += 1;
        let tick = i.tick;
        if let Some(h) = i.hot.get_mut(id) {
            h.used = tick;
            return Some(h.tour.clone());
        }
        let version = fields::is_version(&i.index.get(id)?.stub);
        let json = self.json_of(id.as_str())?;
        i.read_from_sql += 1;
        let tour = Arc::new(Tour::from_json(&json).ok()?);
        if !version {
            let bytes = weight(json.len());
            i.hot_bytes += bytes;
            i.hot.insert(id.clone(), Hot { tour: tour.clone(), bytes, used: tick });
            evict(i);
        }
        Some(tour)
    }

    fn forget(&self, i: &mut Inner, id: &TourId) -> Option<String> {
        if let Some(h) = i.hot.remove(id) {
            i.hot_bytes -= h.bytes;
        }
        let meta = i.index.remove(id)?;
        i.order.retain(|x| x != id);
        if let Err(e) = self.core.sql.exec("DELETE FROM tours WHERE id = ?", vec![SqlStorageValue::String(id.as_str().to_owned())]) {
            worker::console_error!("tours: {} is not removed: {e}", id.as_str());
        }
        Some(meta.path)
    }
}

/// Over the ceiling: the tours not touched for longest go - their rows have them. The last one
/// stays, however big.
fn evict(i: &mut Inner) {
    while i.hot_bytes > MEMORY_BYTES && i.hot.len() > 1 {
        let Some(oldest) = i.hot.iter().min_by_key(|(_, h)| h.used).map(|(id, _)| id.clone()) else { break };
        if let Some(h) = i.hot.remove(&oldest) {
            i.hot_bytes -= h.bytes;
            i.evictions += 1;
        }
    }
}

impl Inner {
    fn stub(&self, id: &TourId) -> Option<Arc<Tour>> {
        self.index.get(id).map(|m| m.stub.clone())
    }
}

/// As the server's GitHub store answers: lists and counts from the stubs, whole tours only
/// for what is shown.
#[async_trait::async_trait]
impl TourStore for Tours {
    async fn get(&self, id: &TourId) -> Option<Arc<Tour>> {
        let mut i = locked(&self.core.inner);
        self.load(&mut i, id)
    }

    async fn list(&self, _codes: Option<&[String]>, allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync)) -> Vec<Arc<Tour>> {
        let mut i = locked(&self.core.inner);
        let ids: Vec<TourId> = i
            .order
            .iter()
            .filter(|id| i.stub(id).is_some_and(|s| !fields::is_version(&s) && allowed(&s)))
            .cloned()
            .collect();
        ids.iter().filter_map(|id| self.load(&mut i, id)).collect()
    }

    async fn page(
        &self,
        _codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
        from: usize,
        count: usize,
    ) -> (Vec<Arc<Tour>>, usize) {
        let mut i = locked(&self.core.inner);
        let mut stubs: Vec<Arc<Tour>> =
            i.order.iter().filter_map(|id| i.stub(id)).filter(|s| !fields::is_version(s) && allowed(s)).collect();
        stubs.sort_by(|a, b| {
            let made = |t: &Arc<Tour>| fields::str_of(t, fields::CREATED_AT);
            (made(b), b.id.as_str().to_owned()).cmp(&(made(a), a.id.as_str().to_owned()))
        });
        let total = stubs.len();
        let page = stubs.iter().skip(from).take(count).filter_map(|s| self.load(&mut i, &s.id)).collect();
        (page, total)
    }

    async fn count(&self, _codes: Option<&[String]>, allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync)) -> usize {
        let i = locked(&self.core.inner);
        i.index.values().filter(|m| !fields::is_version(&m.stub) && allowed(&m.stub)).count()
    }

    async fn access_codes(&self, ids: &[String]) -> Vec<(String, String)> {
        let i = locked(&self.core.inner);
        ids.iter()
            .filter_map(|id| i.stub(&TourId::new(id.clone())).map(|s| (id.clone(), fields::access_code(&s))))
            .collect()
    }

    async fn state_of(&self, id: &TourId) -> Option<(String, String)> {
        let s = locked(&self.core.inner).stub(id)?;
        Some((fields::access_code(&s), fields::str_of(&s, fields::STATE)))
    }

    async fn store(&self, tour: Tour) {
        let mut i = locked(&self.core.inner);
        // The trait has no way to say it failed (a new tour is answered with its id either
        // way); the log is all there is.
        if let Err(e) = self.put(&mut i, tour) {
            worker::console_error!("tours: a tour is not written: {e}");
        }
    }

    async fn remove(&self, id: &TourId) -> bool {
        let mut i = locked(&self.core.inner);
        match self.forget(&mut i, id) {
            Some(path) => {
                i.changed.push((path, None));
                true
            }
            None => false,
        }
    }

    async fn replace(
        &self,
        id: &TourId,
        expected_state: &str,
        next: Tour,
        version_of: &(dyn for<'a> Fn(&'a Tour) -> Option<Tour> + Sync),
    ) -> Result<(), Stale> {
        // One lock around reading, comparing and both writes, as in memory.
        let mut i = locked(&self.core.inner);
        let stored = self.load(&mut i, id).ok_or_else(|| Stale(String::new()))?;
        let stored_state = fields::str_of(&stored, fields::STATE);
        if stored_state != expected_state {
            return Err(Stale(stored_state));
        }
        // The tour first, and a row that is not written is a 409, as MongoDB's store answers
        // a failed write: the client reads the tour again and sends its change once more.
        // Before, `put` only logged it and the save was answered 200 - the change was gone
        // and its sender told it was kept (one save of 554 in the load test of 03.12.2026,
        // README "Нагрузка"). `write` touches nothing in memory when the row fails, so the
        // tour is still the one that was there.
        let version = version_of(&stored);
        if let Err(e) = self.put(&mut i, next) {
            worker::console_error!("tours: {} is not saved, answered 409: {e}", id.as_str());
            return Err(Stale(stored_state));
        }
        // The version after it: losing a history entry is the lesser harm, as in MongoDB's.
        if let Some(version) = version {
            if let Err(e) = self.put(&mut i, version) {
                worker::console_error!("tours: a version of {} is not kept: {e}", id.as_str());
            }
        }
        Ok(())
    }

    async fn versions(&self, id: &TourId, from: usize, count: usize) -> (Vec<Arc<Tour>>, usize) {
        // Without their contents, as MongoDB answers: the list is a date and a comment.
        let i = locked(&self.core.inner);
        let mut mine: Vec<Arc<Tour>> = i
            .order
            .iter()
            .rev()
            .filter_map(|v| i.stub(v))
            .filter(|s| fields::is_version(s) && fields::str_of(s, fields::VERSION_FOR) == id.as_str())
            .collect();
        mine.sort_by_key(|v| std::cmp::Reverse(fields::str_of(v, fields::VERSIONED_AT)));
        let total = mine.len();
        (mine.into_iter().skip(from).take(count).collect(), total)
    }

    fn status(&self, admin: bool) -> serde_json::Value {
        self.status_of(admin)
    }
}

/// The subscriptions, in the same SQLite - and in the branch with the tours: before, they
/// lived in the object's memory and were gone whenever it slept.
#[async_trait::async_trait]
impl SubscriptionStore for Tours {
    async fn add(&self, tour: &str, sub: Subscription) {
        // Subscribing twice from the same browser is one subscription: the row is the same.
        match self.put_subscription(tour, &sub) {
            Ok(()) => self.subscriptions_changed(),
            Err(e) => worker::console_error!("subscriptions: not added: {e}"),
        }
    }

    async fn remove(&self, tour: &str, sub: &Subscription) {
        let s = |v: &str| SqlStorageValue::String(v.to_owned());
        // Marked changed whether or not there was such a row: the cursor's `rows_written` is
        // 0 for a DELETE until it is read (found so 02.12.2026), and writing `s` once more
        // costs nothing.
        match self.core.sql.exec("DELETE FROM subscriptions WHERE tour = ? AND url = ?", vec![s(tour), s(&sub.url)]) {
            Ok(_) => self.subscriptions_changed(),
            Err(e) => worker::console_error!("subscriptions: not removed: {e}"),
        }
    }

    async fn has(&self, tour: &str, sub: &Subscription) -> bool {
        let s = |v: &str| SqlStorageValue::String(v.to_owned());
        self.rows("SELECT 1 FROM subscriptions WHERE tour = ? AND url = ?", vec![s(tour), s(&sub.url)])
            .is_ok_and(|r| !r.is_empty())
    }

    async fn for_tour(&self, tour: &str) -> Vec<Subscription> {
        self.rows(
            "SELECT url, p256dh, auth FROM subscriptions WHERE tour = ? ORDER BY rowid",
            vec![SqlStorageValue::String(tour.to_owned())],
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| match &r[..] {
            [url, p256dh, auth] => Some(Subscription { url: url.clone(), p256dh: p256dh.clone(), auth: auth.clone() }),
            _ => None,
        })
        .collect()
    }

    async fn tours_of(&self, sub: &Subscription) -> Vec<String> {
        self.rows("SELECT DISTINCT tour FROM subscriptions WHERE url = ? ORDER BY tour", vec![SqlStorageValue::String(sub.url.clone())])
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .collect()
    }
}
