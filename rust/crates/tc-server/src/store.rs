//! Where the tours live.
//!
//! **This is the file to read for shared ownership.** The C# in-memory store answers every
//! read with a full clone of the tour - serialised to JSON and parsed back - because
//! otherwise a caller could reach into the store's own copy and change it:
//!
//! ```csharp
//! public Tour GetTour(string tourid) {
//!     var tour = Tours.FirstOrDefault(t => t.Id == tourid);
//!     // return a clone
//!     return JsonConvert.DeserializeObject<Tour>(JsonConvert.SerializeObject(tour));
//! }
//! ```
//!
//! Here a read hands out an `Arc<Tour>`: the tour itself is not copied, only a count of how
//! many people are looking at it. Nobody can change it through that handle, because `Arc`
//! gives out shared references and shared references are read-only - the compiler, not a
//! convention, is what stops it.
//!
//! Writing is where it gets interesting. `Arc::make_mut` clones the tour **only if somebody
//! else is still holding it**, and otherwise edits it where it lies. One copy, made exactly
//! when a copy is unavoidable, instead of one per read.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tc_core::{Tour, TourId};

/// Anything that can answer for the tours.
///
/// Asynchronous because a real database is: every method here is a round trip for the
/// MongoDB implementation, and a server that blocked a worker thread on each one would run
/// out of workers under any load at all. The in-memory store answers immediately and pays
/// nothing for the `async`.
///
/// `#[async_trait]` boxes the futures so that `dyn TourStore` works; a bare `async fn` in a
/// trait is not yet usable through a trait object.
#[async_trait::async_trait]
pub trait TourStore: Send + Sync {
    async fn get(&self, id: &TourId) -> Option<Arc<Tour>>;
    /// Every tour the given access codes may see, in the order they were added.
    ///
    /// Never a version: those live in the same collection and are somebody's history, not a
    /// tour in their list.
    /// Every tour the caller may see.
    ///
    /// `codes` are the access codes worth looking under, or `None` when that cannot be
    /// narrowed - an administrator sees everything. A store with a database behind it should
    /// ask for exactly those rather than read the lot and throw most of it away. `allowed`
    /// still decides: the filter is an optimisation and never the rule.
    async fn list(
        &self,
        codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
    ) -> Vec<Arc<Tour>>;
    /// One page of [`TourStore::list`], and how many tours there are in all.
    ///
    /// For the list screen, which shows a page at a time. The default reads every tour the
    /// caller may see and throws away all but the page; a database should ask for the page
    /// and count the rest, because "every tour the caller may see" is, for an administrator,
    /// every tour there is.
    async fn page(
        &self,
        codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
        from: usize,
        count: usize,
    ) -> (Vec<Arc<Tour>>, usize) {
        let all = self.list(codes, allowed).await;
        let total = all.len();
        (all.into_iter().skip(from).take(count).collect(), total)
    }

    /// How many tours [`TourStore::list`] would answer with. For the rules about how many
    /// tours a code may hold, which need a number and not the tours: the default reads them
    /// all, spendings and all, to count them; a database should count.
    async fn count(
        &self,
        codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
    ) -> usize {
        self.list(codes, allowed).await.len()
    }
    /// The access code of each of these tours that exists, as `(id, code)`.
    ///
    /// For deciding who may hear about a tour without reading it: the tour list asks which
    /// of the tours this browser is subscribed to are the reader's, and the answer needs one
    /// field of each, not the spendings. The default reads them whole, which in memory is a
    /// counter bump; a database should ask for the one field.
    async fn access_codes(&self, ids: &[String]) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for id in ids {
            if let Some(tour) = self.get(&TourId::new(id.clone())).await {
                found.push((id.clone(), crate::fields::access_code(&tour)));
            }
        }
        found
    }
    /// A tour's access code and its `StateGUID`, as `(code, state)` - which changes on every
    /// save, so it is how an open page finds out somebody else saved, without fetching the
    /// tour to compare. The default reads the tour whole; a database should read the two.
    async fn state_of(&self, id: &TourId) -> Option<(String, String)> {
        let tour = self.get(id).await?;
        Some((
            crate::fields::access_code(&tour),
            crate::fields::str_of(&tour, crate::fields::STATE),
        ))
    }
    /// Writes a tour, adding it if its id is new; `false` if it could not be written (the
    /// store has logged why), so that a new tour is not answered as made.
    async fn store(&self, tour: Tour) -> bool;
    /// Removes a tour; `false` if there was none.
    async fn remove(&self, id: &TourId) -> bool;

    /// Replaces a tour, but only while it is still the one the caller looked at.
    ///
    /// This is the soft lock, and it has to be one indivisible step. Checking the state id
    /// in a handler and writing afterwards is two, and between them another request can save
    /// its own version of the tour - which then vanishes, with both clients told they
    /// succeeded. The C# wraps the pair in a per-tour `lock`; this puts the whole decision
    /// where the data is, so no caller can get it wrong.
    ///
    /// `version_of` is given the state about to be replaced and may return a copy to keep
    /// alongside it. It runs inside the same critical section, so the history cannot record
    /// a state that was never stored.
    async fn replace(
        &self,
        id: &TourId,
        expected_state: &str,
        next: Tour,
        version_of: &(dyn for<'a> Fn(&'a Tour) -> Option<Tour> + Sync),
    ) -> Result<(), Refused>;

    /// Rewrites what a kept state says about itself. Read whole and written back: a version
    /// is a tour like any other, so every store already knows how.
    async fn recomment(&self, version: &TourId, comment: &str) {
        if let Some(tour) = self.get(version).await {
            let mut tour = (*tour).clone();
            crate::fields::set(&mut tour, crate::fields::VERSION_COMMENT, comment.into());
            self.store(tour).await;
        }
    }

    /// The kept states of one tour, newest first, and how many there are in all.
    async fn versions(&self, id: &TourId, from: usize, count: usize) -> (Vec<Arc<Tour>>, usize);

    /// Writes out whatever is still only in memory - for a store that writes behind, before
    /// the server stops. The others have nothing to do.
    async fn flush(&self) {}

    /// The same when the server stops: within the time a stop allows, and leaving what does
    /// not make it for the next start. The others have nothing to do.
    async fn flush_before_stop(&self) {
        self.flush().await
    }

    /// What the help page says about where the tours are: `kind` for anybody, and with
    /// `admin` whatever more the store knows. See `/api/Info/storage`.
    fn status(&self, _admin: bool) -> serde_json::Value {
        serde_json::json!({ "kind": "unknown" })
    }
}

/// Why `replace` did not write.
#[derive(Debug)]
pub enum Refused {
    /// Somebody else saved first: this is the state id that is stored now. A 409 - the
    /// client reads the tour again and replays its change on it.
    Stale(String),
    /// The store could not write it (a database error, a row SQLite refused); the tour is
    /// what it was. A 503 - the client keeps the change and sends it again later. Until
    /// 03.12.2026 such a write was a 409, and a store that kept failing made the client
    /// say that somebody else kept changing the tour; in the Worker's store it was even a
    /// 200.
    NotWritten(String),
}

/// Tours held in memory, seeded from a file at startup and never written back.
///
/// `Send + Sync` is what lets axum share one of these across every connection at once, and
/// it is not something to declare - it follows from what the type is made of. `RwLock` and
/// `Arc` are both, so this is too, and the compiler will say so if that ever stops holding.
pub struct InMemoryStore {
    tours: RwLock<HashMap<TourId, Arc<Tour>>>,
    /// Insertion order, so a list can come back the way the file had it.
    order: RwLock<Vec<TourId>>,
}

impl InMemoryStore {
    pub fn empty() -> Self {
        InMemoryStore {
            tours: RwLock::new(HashMap::new()),
            order: RwLock::new(Vec::new()),
        }
    }

    /// Reads the same seed file the C# server reads.
    pub fn from_seed_file(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_seed_json(&text)
    }

    pub fn from_seed_json(text: &str) -> Result<Self, String> {
        // The file is an array of tours, and some entries are blank - the C# skips those by
        // ending up with an empty id, so this does the same rather than failing the boot.
        let values: Vec<serde_json::Value> =
            serde_json::from_str(text).map_err(|e| format!("seed file: {e}"))?;

        let store = InMemoryStore::empty();
        for v in values {
            let Ok(tour) = Tour::from_json(&v.to_string()) else {
                continue;
            };
            if tour.id.as_str().is_empty() {
                continue;
            }
            store.put(tour);
        }
        Ok(store)
    }

    /// Adds a tour, keeping the first of any duplicate ids.
    ///
    /// The seed file contains the same tour id twice under two different access codes. The
    /// C# store keeps a plain list and answers with `FirstOrDefault`, so the first one wins
    /// there; letting the later one overwrite made the tour invisible to the code that
    /// owns it, and the tour list came back two entries short.
    pub fn put(&self, tour: Tour) {
        let id = tour.id.clone();
        let mut tours = crate::lock::write(&self.tours);
        if !tours.contains_key(&id) {
            tours.insert(id.clone(), Arc::new(tour));
            crate::lock::write(&self.order).push(id);
        }
    }

    /// Changes a tour in place, cloning it only if somebody else is reading it right now.
    ///
    /// Unused while the server is read-only; here because it is the other half of the point
    /// this module makes, and it is three lines.
    pub fn update(&self, id: &TourId, f: impl FnOnce(&mut Tour)) -> bool {
        let mut tours = crate::lock::write(&self.tours);
        match tours.get_mut(id) {
            Some(arc) => {
                f(Arc::make_mut(arc));
                true
            }
            None => false,
        }
    }

    pub fn len(&self) -> usize {
        crate::lock::read(&self.tours).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait::async_trait]
impl TourStore for InMemoryStore {
    async fn replace(
        &self,
        id: &TourId,
        expected_state: &str,
        next: Tour,
        version_of: &(dyn for<'a> Fn(&'a Tour) -> Option<Tour> + Sync),
    ) -> Result<(), Refused> {
        // One write lock around read, compare, and both writes. Nothing can interleave.
        let mut tours = crate::lock::write(&self.tours);

        // The Arc is cloned - a counter bump, not a tour - so that the map is free to be
        // written to while the previous state is still in hand for the version.
        let stored = tours.get(id).cloned().ok_or_else(|| Refused::Stale(String::new()))?;
        let stored_state = crate::fields::str_of(&stored, crate::fields::STATE);
        if stored_state != expected_state {
            return Err(Refused::Stale(stored_state));
        }

        if let Some(version) = version_of(&stored) {
            let vid = version.id.clone();
            if tours.insert(vid.clone(), Arc::new(version)).is_none() {
                crate::lock::write(&self.order).push(vid);
            }
        }

        tours.insert(id.clone(), Arc::new(next));
        Ok(())
    }

    async fn page(
        &self,
        codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
        from: usize,
        count: usize,
    ) -> (Vec<Arc<Tour>>, usize) {
        // The same order the database answers in: newest first by the day it was made, with
        // the id to break a tie. A list that reads one way against MongoDB and another way
        // against the seed file is a list nobody can check.
        let mut all = self.list(codes, allowed).await;
        all.sort_by(|a, b| {
            let made = |t: &Arc<Tour>| crate::fields::str_of(t, crate::fields::CREATED_AT);
            (made(b), b.id.as_str().to_owned()).cmp(&(made(a), a.id.as_str().to_owned()))
        });
        let total = all.len();
        (all.into_iter().skip(from).take(count).collect(), total)
    }

    fn status(&self, admin: bool) -> serde_json::Value {
        let mut v = serde_json::json!({ "kind": "InMemory" });
        if admin {
            v["tours"] = crate::lock::read(&self.tours).len().into();
        }
        v
    }

    async fn versions(&self, id: &TourId, from: usize, count: usize) -> (Vec<Arc<Tour>>, usize) {
        let tours = crate::lock::read(&self.tours);

        // Walked in the order they were written, not in whatever order the map holds them:
        // two versions of the same tour can share a timestamp to the second, and then the
        // map's order is the only thing deciding which of them is "newest" - which is to say
        // nothing is.
        let order = crate::lock::read(&self.order);
        let mut mine: Vec<Arc<Tour>> = order
            .iter()
            .rev()
            .filter_map(|i| tours.get(i))
            .filter(|t| {
                crate::fields::is_version(t)
                    && crate::fields::str_of(t, crate::fields::VERSION_FOR) == id.as_str()
            })
            .cloned()
            .collect();

        // Newest first: the version somebody wants is nearly always the last one. A stable
        // sort, so anything written within the same second keeps the order it was written
        // in rather than swapping about between requests.
        mine.sort_by(|a, b| {
            crate::fields::str_of(b, crate::fields::VERSIONED_AT)
                .cmp(&crate::fields::str_of(a, crate::fields::VERSIONED_AT))
        });

        let total = mine.len();
        (mine.into_iter().skip(from).take(count).collect(), total)
    }

    async fn store(&self, tour: Tour) -> bool {
        let id = tour.id.clone();
        let mut tours = crate::lock::write(&self.tours);
        if tours.insert(id.clone(), Arc::new(tour)).is_none() {
            crate::lock::write(&self.order).push(id);
        }
        true
    }

    async fn remove(&self, id: &TourId) -> bool {
        let mut tours = crate::lock::write(&self.tours);
        if tours.remove(id).is_some() {
            crate::lock::write(&self.order).retain(|i| i != id);
            true
        } else {
            false
        }
    }

    async fn get(&self, id: &TourId) -> Option<Arc<Tour>> {
        // `.cloned()` on an Option<&Arc<Tour>> clones the Arc - a counter bump - and not
        // the tour behind it. This is the line the C# spends a JSON round trip on.
        crate::lock::read(&self.tours).get(id).cloned()
    }

    async fn list(
        &self,
        _codes: Option<&[String]>,
        allowed: &(dyn for<'a> Fn(&'a Tour) -> bool + Sync),
    ) -> Vec<Arc<Tour>> {
        // Nothing to narrow: everything is already in hand.
        let tours = crate::lock::read(&self.tours);
        crate::lock::read(&self.order)
            .iter()
            .filter_map(|id| tours.get(id))
            .filter(|t| !crate::fields::is_version(t))
            .filter(|t| allowed(t))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> InMemoryStore {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/zscph2y.tour.json");
        let one = std::fs::read_to_string(path).unwrap();
        InMemoryStore::from_seed_json(&format!("[{one}]")).unwrap()
    }

    #[tokio::test]
    async fn reads_a_tour_without_copying_it() {
        let store = seed();
        let id = TourId::new("zscph2y");
        let a = store.get(&id).await.unwrap();
        let b = store.get(&id).await.unwrap();
        // Two handles onto the same tour, not two tours.
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.persons.len(), 10);
    }

    #[tokio::test]
    async fn writing_while_somebody_reads_leaves_the_reader_alone() {
        let store = seed();
        let id = TourId::new("zscph2y");

        let held = store.get(&id).await.unwrap();
        let name_before = held.name.clone();

        store.update(&id, |t| t.name = "renamed".to_owned());

        // The reader still sees what it was given: make_mut copied rather than reaching
        // into a tour somebody was holding.
        assert_eq!(held.name, name_before);
        assert_eq!(store.get(&id).await.unwrap().name, "renamed");
    }

    #[tokio::test]
    async fn a_missing_tour_is_none() {
        assert!(seed().get(&TourId::new("nope")).await.is_none());
    }
}
