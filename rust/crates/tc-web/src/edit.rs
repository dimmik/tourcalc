//! Changing a tour, and saving it.
//!
//! Every edit is the same shape: take the tour that is on screen, produce a changed one,
//! and PATCH the whole thing. That is how the app has always saved - the API has no
//! finer-grained calls - and it is why the functions here take `&Tour` and return `Tour`
//! rather than mutating in place: the caller keeps what it had until the server has agreed,
//! and can put it back if it has not.

use crate::i18n::t;
use tc_core::{Cents, Kind, Person, PersonId, Spending, SpendingId, Split, Tour};

/// A new id, in the style the app uses: short, lowercase, URL-safe.
///
/// The C# builds one from the clock plus a little randomness. So does this, with the clock
/// the browser has; ids only have to be unique within a tour, and two edits a millisecond
/// apart on the same device are not a thing that happens.
pub fn new_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    // The tests run natively, where there is no browser to ask: the system clock and a
    // counter instead, which is all an id in a test needs to be.
    let (ms, noise) = if cfg!(target_arch = "wasm32") {
        (js_sys::Date::now() as u64, (js_sys::Math::random() * 1024.0) as u64)
    } else {
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        (ms, COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 1024)
    };
    let mut n = ms.wrapping_mul(1024).wrapping_add(noise);
    let mut out = String::new();
    for _ in 0..7 {
        out.push(ALPHABET[(n % ALPHABET.len() as u64) as usize] as char);
        n /= ALPHABET.len() as u64;
    }
    out
}

/// What the spending dialog collects.
///
/// Serialisable because it is also what sits in the offline queue: an edit is remembered as
/// the intention behind it, so that it can be replayed onto a tour that has changed since.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SpendingDraft {
    /// When it was entered, `2026-10-16T10:00:00`, local - stamped by `queue::push`. A new
    /// expense takes its time of day from here: the queue carries the edit out again at every
    /// sync, and asking the clock then dated one entered on a train at 10:00 by the 18:00 sync.
    /// `None` in drafts queued before it existed: those get the time they are carried out at.
    #[serde(default)]
    pub entered_at: Option<String>,
    /// Which spending this is about.
    ///
    /// `None` only while the dialog is open. The id is settled when the edit is *recorded*,
    /// not when it is applied - otherwise replaying a queued "add" a second time would
    /// invent a second id and leave two copies of one taxi fare. Assigning it up front makes
    /// the operation say exactly one thing, however many times it is carried out.
    pub id: Option<SpendingId>,
    pub description: String,
    pub category: String,
    pub amount: Cents,
    pub from: PersonId,
    pub everyone: bool,
    pub to: Vec<PersonId>,
    /// Whether the people in `to` share it by weight, or equally. By weight unless somebody
    /// says otherwise - the app's own default, and the one every expense entered through it
    /// carries. This form used to have no such choice and saved every partial split as
    /// equal, so a trip's expenses for "the grown-ups" ignored the weights they were given,
    /// and editing one entered in the app quietly changed how it was divided.
    ///
    /// Defaulted when read back: an edit queued before the field existed is by weight.
    #[serde(default = "by_weight")]
    pub by_weight: bool,
    /// The day it happened, `YYYY-MM-DD`. Empty means "leave whatever is stored", which is
    /// what an expense entered without touching the field should do - the app fills it in
    /// with today when the spending is new.
    #[serde(default)]
    pub date: String,
    /// A colour marks a row out in the list: a tourist tax for the whole group, an
    /// unexpected fine. Empty is the ordinary case.
    #[serde(default)]
    pub colour: String,
    /// Which of the tour's currencies the amount is in. Empty leaves what is stored, which
    /// is what an edit that never touched the field should do.
    #[serde(default)]
    pub currency_id: String,
    /// Whether this edits an expense that was already there, as opposed to adding one.
    ///
    /// Replayed onto a tour where that expense is gone - somebody deleted it while this
    /// edit waited for a network - an edit is dropped rather than bringing the expense back.
    /// Without it the two cases looked alike: "no spending with this id" was taken to mean
    /// "not added yet", and a deleted taxi fare returned with the edit. False when read from
    /// an edit queued before the field existed, which is how those were treated anyway.
    #[serde(default)]
    pub editing: bool,
    /// Whether `amount` is hundredths - the currency's cents as they were when the edit was
    /// made. Waiting in the queue while somebody switched that currency's cents, it would be
    /// read in the other unit: 12 € as 0,12 € or 1 200 €. `None` for an edit queued before
    /// this was recorded - taken as it is, as it always was.
    #[serde(default)]
    pub in_cents: Option<bool>,
    /// Opened to record what somebody else pays - from "who pays next" or their card: saving
    /// it leaves alone whom this device's next expense starts from (see [`default_payer`]).
    ///
    /// Kept with a draft left unsaved, not skipped: typed into for Dima, closed, and carried
    /// into the next plain "+ Spend", a draft that forgot this made Dima whom this phone's
    /// expenses start from the moment it was saved. Queued with the edit too, where nothing
    /// reads it; absent from an older one, which is "no".
    #[serde(default)]
    pub on_behalf: bool,
    /// Recorded from the menu's shopping: the products it pays for. Saving it marks them
    /// recorded with this expense (see `tc_core::menu::Purchase::spending`) - not bought:
    /// that is a tick of its own.
    /// Empty for anything else, and for anything queued before the menu.
    #[serde(default)]
    pub purchases: Vec<String>,
    /// The days of the plan each of those products was bought for, in the same order, when
    /// only some: the part of it this records (see `tc_core::menu::Menu::record_on`). Empty,
    /// or none for a product - bought for the whole trip. Per product, since one receipt can
    /// hold bread for the whole trip and the rest of the meat for Saturday to Tuesday.
    #[serde(default)]
    pub days_of: Vec<Vec<u32>>,
    /// Which line of each of those products it pays for, in the same order: a split-off
    /// line's id, or "" (or nothing) for the rest - see `tc_core::menu::Purchase::splits`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<String>,
}

/// Whom a new expense starts from: whoever this device last recorded one for, as long as
/// they are still on the tour; failing that, whoever paid the latest real expense; failing
/// that, the first person.
///
/// The app's rule (`TourPage.razor`, `GetDefaultFromGuid`). This client used to start every
/// expense from the first person in the list, so whoever held the phone picked themselves
/// out of it every time. The rows the app writes itself - "X …" for a payment marked paid,
/// "Family …" inside a family - are not somebody paying, and are passed over.
pub fn default_payer(tour: &Tour, remembered: Option<&str>) -> PersonId {
    if let Some(id) = remembered.filter(|id| tour.persons.iter().any(|p| p.id.as_str() == *id)) {
        return PersonId::new(id);
    }
    tour.spendings
        .iter()
        .filter(|s| s.kind == Kind::Real)
        .filter(|s| !s.description.starts_with("X ") && !s.description.starts_with("Family "))
        .filter(|s| tour.person(&s.from).is_some())
        .max_by(|a, b| a.when().cmp(&b.when()))
        .map(|s| s.from.clone())
        .or_else(|| tour.persons.first().map(|p| p.id.clone()))
        .unwrap_or_else(|| PersonId::new(""))
}

/// `amount`, recorded as hundredths or not, in the unit `currency` counts in now.
fn in_units_now(amount: Cents, recorded: Option<bool>, tour: &Tour, currency: &tc_core::CurrencyId) -> Cents {
    match recorded {
        Some(was) if was != tour.counts_cents(currency) => {
            if was {
                tc_core::money::convert(amount, 1, 100)
            } else {
                Cents(amount.0.saturating_mul(100))
            }
        }
        _ => amount,
    }
}

fn by_weight() -> bool {
    true
}

/// The split a draft describes, for these people.
fn split_for(by_weight: bool, to: Vec<PersonId>) -> Split {
    if by_weight {
        Split::ByWeight(to)
    } else {
        Split::Equally(to)
    }
}

impl SpendingDraft {
    /// A blank draft, with the sensible defaults the app starts from.
    pub fn new(tour: &Tour) -> SpendingDraft {
        SpendingDraft {
            entered_at: None,
            id: None,
            description: String::new(),
            category: last_category(tour),
            amount: Cents::ZERO,
            from: default_payer(tour, crate::settings::remembered_payer(tour.id.as_str()).as_deref()),
            everyone: true,
            to: Vec::new(),
            by_weight: true,
            date: today(),
            colour: String::new(),
            // The one the amounts are being read in, not the tour's own: if the screen is
            // in euro, what somebody is typing in is almost certainly euro too. The app
            // starts a new expense the same way.
            currency_id: tour.currency().id.as_str().to_owned(),
            editing: false,
            in_cents: None,
            on_behalf: false,
            purchases: Vec::new(),
            days_of: Vec::new(),
            splits: Vec::new(),
        }
    }

    /// A new expense that `payer` pays, recorded by somebody else.
    pub fn paid_by(tour: &Tour, payer: &PersonId) -> SpendingDraft {
        SpendingDraft {
            entered_at: None,
            from: payer.clone(),
            on_behalf: true,
            ..SpendingDraft::new(tour)
        }
    }

    pub fn of(spending: &Spending) -> SpendingDraft {
        let (everyone, to) = match &spending.split {
            Split::Everyone => (true, Vec::new()),
            Split::Equally(to) | Split::ByWeight(to) => (false, to.clone()),
        };
        // For an expense for everyone, the choice it would go back to if "everyone" were
        // switched off - which is what the stored format remembers.
        let by_weight = match &spending.split {
            Split::Everyone => !matches!(spending.remembered_split, Some(Split::Equally(_))),
            Split::Equally(_) => false,
            Split::ByWeight(_) => true,
        };
        SpendingDraft {
            entered_at: None,
            id: Some(spending.id.clone()),
            description: spending.description.clone(),
            category: spending.category.clone(),
            amount: spending.amount,
            from: spending.from.clone(),
            everyone,
            to,
            by_weight,
            date: spending.day().unwrap_or_default().to_owned(),
            colour: tc_core::extras::str_of(&spending.extras, COLOUR),
            currency_id: spending.currency.id.as_str().to_owned(),
            editing: true,
            in_cents: None,
            on_behalf: false,
            purchases: Vec::new(),
            days_of: Vec::new(),
            splits: Vec::new(),
        }
    }

    /// Why this cannot be saved, if it cannot.
    /// Everything wrong with it, in the app's words and all at once.
    ///
    /// All at once because they are independent: told only the first, somebody fixes it,
    /// presses save, and is told the next one. The app lists them together and so does this.
    ///
    /// "What for" is on the list, which it was not before: an expense with no description is
    /// a line in the list that says only how much, and a week later nobody knows what it
    /// was.
    pub fn problems(&self) -> Vec<&'static str> {
        let mut wrong = Vec::new();
        if self.amount.0 == 0 {
            wrong.push(t().checks.amount_zero);
        }
        if self.description.trim().is_empty() {
            wrong.push(t().checks.no_description);
        }
        if !self.everyone && self.to.is_empty() {
            wrong.push(t().checks.for_nobody);
        }
        if self.from.as_str().is_empty() {
            wrong.push(t().checks.no_payer);
        }
        wrong
    }
}

/// The field the app keeps a row's colour in.
pub const COLOUR: &str = "Color";
/// And the date, which `tc-core` reads but does not model as a field of its own.
pub const SPENDING_DATE: &str = "SpendingDate";

/// Today, as the app writes a date: `YYYY-MM-DD`.
pub fn today() -> String {
    now().chars().take(10).collect()
}

/// The device's wall-clock time, `2026-10-16T17:05:09` - no zone, the way the app writes an
/// expense's date. Local, not UTC: `toISOString` gave the UTC day, and an expense entered
/// before 02:00 in Belgrade was dated the day before.
pub fn now() -> String {
    // Native tests have no JavaScript clock to ask; a fixed afternoon stands in for it.
    if cfg!(test) {
        return "2026-10-16T15:00:00".to_owned();
    }
    let d = js_sys::Date::new_0();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds()
    )
}

/// A new record's date: the day chosen, at the time it is entered. Midnight on every new
/// expense showed "00:00" on each of them and left a day's expenses in no order at all -
/// they are sorted by this stamp.
fn date_new(spending: &mut Spending, day: &str, entered_at: Option<&str>) {
    let at = entered_at.map(str::to_owned).unwrap_or_else(now);
    let time = at.get(10..).unwrap_or("T00:00:00").to_owned();
    tc_core::extras::set(&mut spending.extras, SPENDING_DATE, format!("{day}{time}").into());
}

/// The category the last real spending used - what the app offers first.
fn last_category(tour: &Tour) -> String {
    tour.spendings
        .iter()
        .rev()
        .find(|s| s.kind == Kind::Real && !s.category.trim().is_empty())
        .map(|s| s.category.clone())
        .unwrap_or_default()
}

/// Every category already used in this tour, for the picker.
pub fn categories(tour: &Tour) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for s in &tour.spendings {
        let c = s.category.trim();
        if !c.is_empty() && !seen.iter().any(|x| x == c) {
            seen.push(c.to_owned());
        }
    }
    seen.sort();
    seen
}

/// The tour with this spending added or replaced.
pub fn put_spending(tour: &Tour, draft: &SpendingDraft) -> Tour {
    let mut next = put_spending_only(tour, draft);
    // The products it was recorded from now point at it - replayed onto a tour whose menu is
    // gone, there is nothing to point from, and the expense is recorded all the same.
    if let (false, Some(id)) = (draft.purchases.is_empty(), &draft.id) {
        if let Some(mut menu) = tc_core::menu::Menu::of(&next) {
            // Recorded, not ticked: the tick is the group's own - see `Purchase::bought`.
            let exists = |s: &str| next.spendings.iter().any(|x| x.id.as_str() == s);
            for (i, product) in draft.purchases.iter().enumerate() {
                if let Some(split) = draft.splits.get(i).filter(|s| !s.is_empty()) {
                    if let Some(s) = menu.purchase_mut(product).split_mut(split) {
                        s.spending = Some(id.as_str().to_owned());
                    }
                    continue;
                }
                match draft.days_of.get(i).filter(|days| !days.is_empty()) {
                    None => menu.purchase_mut(product).spending = Some(id.as_str().to_owned()),
                    Some(days) => menu.record_on(product, days, id.as_str(), exists),
                }
            }
            menu.put(&mut next);
        }
    }
    next
}

fn put_spending_only(tour: &Tour, draft: &SpendingDraft) -> Tour {
    let mut next = tour.clone();

    // Planned payments are the settlement's own; they are recomputed from the real
    // spendings, so an edit must not leave the old ones lying about.
    next.spendings.retain(|s| s.kind != Kind::Planned);

    let split = if draft.everyone {
        Split::Everyone
    } else {
        split_for(draft.by_weight, draft.to.clone())
    };

    let id = draft
        .id
        .clone()
        .unwrap_or_else(|| SpendingId::new(String::new()));

    match next.spendings.iter_mut().find(|s| s.id == id) {
        Some(existing) => {
            existing.description = draft.description.clone();
            existing.category = draft.category.clone();
            let currency = if draft.currency_id.is_empty() {
                existing.currency.id.clone()
            } else {
                tc_core::CurrencyId::new(draft.currency_id.clone())
            };
            existing.amount = in_units_now(draft.amount, draft.in_cents, tour, &currency);
            existing.from = draft.from.clone();
            set_date(existing, &draft.date);
            set_colour(existing, &draft.colour);
            // What the form had before "everyone" was switched on is kept, as the stored
            // format does.
            if matches!(split, Split::Everyone) {
                let chosen = match (&existing.split, &existing.remembered_split) {
                    (Split::Equally(to) | Split::ByWeight(to), _) => to.clone(),
                    (Split::Everyone, Some(Split::Equally(to) | Split::ByWeight(to))) => to.clone(),
                    _ => Vec::new(),
                };
                existing.remembered_split = Some(split_for(draft.by_weight, chosen));
            }
            existing.split = split;
            set_currency(existing, tour, &draft.currency_id);
        }
        // Not there, and it was: somebody else deleted it. Their delete stands.
        None if draft.editing => return tour.clone(),
        // Not there: this is the add. Replaying it again finds the spending and updates it
        // instead of adding a second one.
        None => {
            let currency = tour
                .currencies
                .iter()
                .find(|c| c.id.as_str() == draft.currency_id)
                .cloned()
                .unwrap_or_else(|| tour.currency().clone());
            let mut fresh = Spending {
                id,
                description: draft.description.clone(),
                category: draft.category.clone(),
                amount: in_units_now(draft.amount, draft.in_cents, tour, &currency.id),
                currency,
                from: draft.from.clone(),
                remembered_split: matches!(split, Split::Everyone)
                    .then(|| split_for(draft.by_weight, Vec::new())),
                split,
                kind: Kind::Real,
                extras: Default::default(),
            };
            // A new expense always carries a date: without one the app reads it as the day
            // the record was created, which is not what somebody entering last Tuesday's
            // taxi means.
            let when = if draft.date.is_empty() {
                today()
            } else {
                draft.date.clone()
            };
            date_new(&mut fresh, &when, draft.entered_at.as_deref());
            set_colour(&mut fresh, &draft.colour);
            next.spendings.push(fresh);
        }
    }
    next
}

/// Writes the day, keeping the time part the stored value had.
///
/// The field is a full timestamp in the data - `2021-08-14T09:12:33.4Z` - and the form only
/// offers a day. Replacing the whole thing with midnight would quietly reorder the list of
/// a day's expenses, which are sorted by it.
fn set_date(spending: &mut Spending, day: &str) {
    if day.is_empty() {
        return;
    }
    // The time from whatever the expense is dated by - `SpendingDate`, or for one entered
    // before that existed, `DateCreated`. Reading only the first stamped every save of an
    // old expense at midnight, and it sank below the ones entered later that same day.
    let existing = spending.when().unwrap_or_default().to_owned();
    let rest = existing.get(10..).unwrap_or("");
    let stamp = if rest.is_empty() {
        format!("{day}T00:00:00")
    } else {
        format!("{day}{rest}")
    };
    tc_core::extras::set(&mut spending.extras, SPENDING_DATE, stamp.into());
}

/// Puts the expense in the currency the form chose.
///
/// Only when the tour actually has that one: a currency it does not list is not a currency,
/// and writing it would make the amount unconvertible - the arithmetic treats such an expense
/// as already being in whatever is on screen, which is how a tour comes to show one figure in
/// dinars and a different one in euro.
fn set_currency(spending: &mut Spending, tour: &Tour, id: &str) {
    if let Some(c) = tour.currencies.iter().find(|c| c.id.as_str() == id) {
        spending.currency = c.clone();
    }
}

/// The people of a tour in the order the app lists them: by name, with anybody paid for
/// sitting under whoever pays for them.
///
/// The C# sorts on the parent's name with the child's appended, which is what puts the
/// family together and keeps it in one piece.
pub fn sorted_people(tour: &Tour) -> Vec<tc_core::Person> {
    // "Together" in front of every name down the chain, as the app does
    // (`SortedByNameAndDependency`): a family stays under its payer, and people who are
    // together stand side by side.
    fn key(p: &tc_core::Person, tour: &Tour, depth: usize) -> String {
        if depth > 50 {
            return String::new();
        }
        match p.parent.as_ref().and_then(|id| tour.person(id)) {
            Some(parent) => format!("{}{}", key(parent, tour, depth + 1), order_key(p)),
            None => order_key(p),
        }
    }
    let mut people = tour.persons.clone();
    people.sort_by_key(|p| key(p, tour, 0));
    people
}

fn set_colour(spending: &mut Spending, colour: &str) {
    if colour.trim().is_empty() {
        tc_core::extras::remove(&mut spending.extras, COLOUR);
    } else {
        tc_core::extras::set(&mut spending.extras, COLOUR, colour.trim().into());
    }
}

pub fn remove_spending(tour: &Tour, id: &SpendingId) -> Tour {
    let mut next = tour.clone();
    next.spendings
        .retain(|s| &s.id != id && s.kind != Kind::Planned);
    next
}

/// What the person dialog collects.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PersonDraft {
    pub id: Option<PersonId>,
    pub name: String,
    pub weight: i32,
    pub parent: Option<PersonId>,
    /// Whether this edits somebody already in the tour. See [`SpendingDraft::editing`].
    #[serde(default)]
    pub editing: bool,
    /// "Together": people with the same text stand next to each other in lists - the app's
    /// `FamilyId`, see [`family_of`]. `None` leaves whatever is stored: an edit queued before
    /// this field existed must not wipe a value set since. `Some("")` clears it.
    #[serde(default)]
    pub family: Option<String>,
    /// "Vices": who a spending "for the hedonists" is split between. `None` leaves whatever
    /// is stored, as `family` does - an edit queued before this field existed must not undo
    /// one set since.
    #[serde(default)]
    pub vices: Option<Vices>,
    /// "First settle among themselves", for everybody with the same "together". `None` -
    /// nobody touched it: see [`together_first`] for what it then is.
    #[serde(default)]
    pub together_first: Option<bool>,
}

/// "Vices" as the person dialog sets it. See [`tc_core::Person::has_vices`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Vices {
    /// Nothing stored: from the weight, 100 and over - yes.
    ByWeight,
    Yes,
    No,
}

impl Vices {
    pub fn of(p: &Person) -> Vices {
        match p.vices_set() {
            None => Vices::ByWeight,
            Some(true) => Vices::Yes,
            Some(false) => Vices::No,
        }
    }
}

/// The field the app keeps "together" in: people sharing it are listed side by side (the app
/// puts it in front of the name, `PersonNameWithFamily`). The arithmetic reads it only where
/// `TogetherFirst` is ticked - and that is not `GroupId`, a different thing.
pub const FAMILY: &str = tc_core::extras::TOGETHER;

pub fn family_of(p: &Person) -> String {
    p.together().unwrap_or_default()
}

/// Whether `who` with this "together" text settles with the others of it first, when the tick
/// itself was not touched: as the others have it, so that somebody joining them is asked
/// nothing; and with nobody else there, as `who` had it, so that a text can be retyped.
pub fn together_first(tour: &Tour, who: Option<&PersonId>, text: &str) -> bool {
    let text = tc_core::together_key(text);
    if text.is_empty() {
        return false;
    }
    let same = |p: &Person| p.together_key().as_ref() == Some(&text);
    let me = who.and_then(|id| tour.person(id));
    let mut others = tour
        .persons
        .iter()
        .filter(|p| Some(&p.id) != who && same(p))
        .peekable();
    let mine = me.is_some_and(Person::together_first);
    if others.peek().is_none() {
        return mine;
    }
    others.any(Person::together_first) || (mine && me.is_some_and(same))
}

/// Where somebody who pays for themselves stands in a list: "together" first, then the name,
/// run together as the app does - so a group sits where its name falls among everybody
/// else's, and the two clients show one order.
///
/// "ё" is read as "е". The app compares by the language's rules (.NET's culture comparison),
/// which put "Ёжик" between "Егор" and "Женя"; compared by code point, "ё" comes after "я",
/// and Ёжик went to the end of the list here and nowhere near it there. Nothing short of a
/// collation library matches .NET everywhere; this is the case the tours actually meet.
pub fn order_key(p: &Person) -> String {
    tc_core::together_key(&format!("{}{}", family_of(p), p.name))
}

impl PersonDraft {
    pub fn new() -> PersonDraft {
        PersonDraft {
            id: None,
            name: String::new(),
            // A whole share. The app's default, and the reason weights are in hundredths.
            weight: 100,
            parent: None,
            editing: false,
            family: None,
            vices: None,
            together_first: None,
        }
    }

    pub fn of(p: &Person) -> PersonDraft {
        PersonDraft {
            id: Some(p.id.clone()),
            name: p.name.clone(),
            weight: p.weight,
            parent: p.parent.clone(),
            editing: true,
            family: Some(family_of(p)),
            vices: Some(Vices::of(p)),
            together_first: None,
        }
    }

    pub fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            return Some(t().checks.no_name);
        }
        if self.weight <= 0 {
            return Some(t().checks.no_weight);
        }
        None
    }
}

pub fn put_person(tour: &Tour, draft: &PersonDraft) -> Tour {
    let mut next = tour.clone();
    next.spendings.retain(|s| s.kind != Kind::Planned);

    let id = draft
        .id
        .clone()
        .unwrap_or_else(|| PersonId::new(String::new()));

    let person = match next.persons.iter_mut().position(|p| p.id == id) {
        Some(i) => {
            let existing = &mut next.persons[i];
            existing.name = draft.name.trim().to_owned();
            existing.weight = draft.weight;
            existing.parent = draft.parent.clone();
            i
        }
        // Removed by somebody else while this waited: their removal stands.
        None if draft.editing => return tour.clone(),
        None => {
            next.persons.push(Person {
                id,
                name: draft.name.trim().to_owned(),
                weight: draft.weight,
                parent: draft.parent.clone(),
                group: None,
                extras: Default::default(),
            });
            next.persons.len() - 1
        }
    };
    if let Some(family) = &draft.family {
        let text = family.trim();
        let who = next.persons[person].id.clone();
        let first = draft
            .together_first
            .unwrap_or_else(|| together_first(&next, Some(&who), text));
        let extras = &mut next.persons[person].extras;
        match text {
            "" => tc_core::extras::remove(extras, FAMILY),
            text => tc_core::extras::set(extras, FAMILY, text.into()),
        }
        // One answer for all of them: kept on each, so that it outlives any one leaving.
        let key = tc_core::extras::TOGETHER_FIRST;
        let same = tc_core::together_key(text);
        for p in &mut next.persons {
            if p.id != who && (text.is_empty() || p.together_key().as_ref() != Some(&same)) {
                continue;
            }
            if first && !text.is_empty() {
                tc_core::extras::set(&mut p.extras, key, true.into());
            } else {
                tc_core::extras::remove(&mut p.extras, key);
            }
        }
    }
    if let Some(vices) = draft.vices {
        let extras = &mut next.persons[person].extras;
        let key = tc_core::extras::VICES;
        match vices {
            Vices::ByWeight => tc_core::extras::remove(extras, key),
            Vices::Yes => tc_core::extras::set(extras, key, true.into()),
            Vices::No => tc_core::extras::set(extras, key, false.into()),
        }
    }
    next
}

// --- the people somebody pays for ---------------------------------------------------------

/// A row of "Дима pays for": one of the people Дима pays for, or one being added.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DependantDraft {
    /// Somebody already in the tour; `None` only while a new one is being typed - the id is
    /// settled when the edit is recorded (`settle_dependant_ids`), so a replay finds them.
    pub id: Option<PersonId>,
    pub name: String,
    pub weight: i32,
}

impl DependantDraft {
    /// The row at the end for the next one: a whole share, as a new person starts.
    pub fn blank() -> DependantDraft {
        DependantDraft { id: None, name: String::new(), weight: 100 }
    }

    pub fn is_spare(&self) -> bool {
        self.id.is_none() && self.name.trim().is_empty()
    }
}

/// Whom `payer` pays for, as rows of the dialog, with the spare row at the end.
pub fn dependants_of(tour: &Tour, payer: &PersonId) -> Vec<DependantDraft> {
    let mut rows: Vec<DependantDraft> = tour
        .persons
        .iter()
        .filter(|p| p.parent.as_ref() == Some(payer))
        .map(|p| DependantDraft { id: Some(p.id.clone()), name: p.name.clone(), weight: p.weight })
        .collect();
    rows.push(DependantDraft::blank());
    rows
}

/// Row `at` renamed, and exactly one spare row kept at the end - as in the currencies dialog,
/// and for the same reason: somebody already paid for whose name is retyped stays who they
/// are, not dropped as a spare.
pub fn rename_dependant(rows: &mut Vec<DependantDraft>, at: usize, text: String) {
    if let Some(row) = rows.get_mut(at) {
        row.name = text;
    }
    while rows.last().is_some_and(DependantDraft::is_spare) {
        rows.pop();
    }
    rows.push(DependantDraft::blank());
}

/// What stops these rows from being saved, if anything.
pub fn dependant_problems(rows: &[DependantDraft]) -> Vec<&'static str> {
    let kept: Vec<&DependantDraft> = rows.iter().filter(|r| !r.is_spare()).collect();
    let mut wrong = Vec::new();
    if kept.iter().any(|r| r.name.trim().is_empty()) {
        wrong.push(t().checks.no_name);
    }
    if kept.iter().any(|r| r.weight <= 0) {
        wrong.push(t().checks.no_weight);
    }
    wrong
}

/// Every new row given its id now, when the edit is recorded - see [`settle_new_ids`].
pub fn settle_dependant_ids(rows: &mut [DependantDraft]) {
    for r in rows.iter_mut().filter(|r| r.id.is_none() && !r.name.trim().is_empty()) {
        r.id = Some(PersonId::new(new_id()));
    }
}

/// The tour with `payer` paying for exactly these people.
///
/// Those already in the tour get the name and weight the dialog has; the new ones join, paid
/// for by `payer`. One who was paid for by `payer` and is no longer among the rows pays for
/// themselves again - taken out of the family, not out of the tour: they may have paid for
/// things, and their share of every expense is still theirs.
///
/// A replay onto a tour where `payer` is gone, or is now paid for by somebody else, changes
/// nothing: only somebody paying for themselves pays for others.
pub fn put_dependants(tour: &Tour, payer: &PersonId, rows: &[DependantDraft]) -> Tour {
    let fit = tour.persons.iter().any(|p| &p.id == payer && p.parent.is_none());
    if !fit {
        return tour.clone();
    }
    let mut next = tour.clone();
    next.spendings.retain(|s| s.kind != Kind::Planned);
    let rows: Vec<&DependantDraft> = rows.iter().filter(|r| !r.is_spare()).collect();

    for p in next.persons.iter_mut().filter(|p| p.parent.as_ref() == Some(payer)) {
        if !rows.iter().any(|r| r.id.as_ref() == Some(&p.id)) {
            p.parent = None;
        }
    }
    for r in rows {
        let id = r.id.clone().unwrap_or_else(|| PersonId::new(new_id()));
        match next.persons.iter_mut().find(|p| p.id == id) {
            Some(p) => {
                p.name = r.name.trim().to_owned();
                p.weight = r.weight;
                p.parent = Some(payer.clone());
            }
            None => next.persons.push(Person {
                id,
                name: r.name.trim().to_owned(),
                weight: r.weight,
                parent: Some(payer.clone()),
                group: None,
                extras: Default::default(),
            }),
        }
    }
    next
}

/// Removes a person - unless an expense still holds them, and then nothing changes.
///
/// The screen asks before recording this (see `tc_core::removal`), so a refusal here is
/// the rare case of a queued removal replayed onto a tour where somebody has since recorded
/// an expense paid by them: that expense is kept, and so are they.
pub fn remove_person(tour: &Tour, id: &PersonId) -> Tour {
    tc_core::removal::without_person(tour, id).unwrap_or_else(|| tour.clone())
}

// --- the tour itself ----------------------------------------------------------------------

/// What the tour dialog collects: the properties that are not people and not expenses.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TourDraft {
    pub name: String,
    /// How many days the trip lasted - what the per-day figures divide by.
    pub days: i64,
    /// Hidden from the default list.
    pub archived: bool,
    /// Everybody sees the payments to make. It changes nothing in the arithmetic; it says
    /// out loud that the tour is being wound up.
    pub finalizing: bool,
    /// The Menu tab: food by the day and what to buy. `None` leaves it as it is - and is
    /// what an edit queued before the menu existed says.
    #[serde(default)]
    pub menu: Option<bool>,
    /// The access code's menu template, as an edit queued by an older client carried it: new
    /// clients never set it. Still honoured - switching the menu on starts from it - so that
    /// such an edit does what its reader saw. Carried in the edit, not looked up when it is
    /// carried out, so that a replay does the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<tc_core::menu::Menu>,
}

impl TourDraft {
    pub fn of(tour: &Tour) -> TourDraft {
        TourDraft {
            name: tour.name.clone(),
            days: tc_core::extras::int_of(&tour.extras, tc_core::extras::DURATION).unwrap_or(5),
            archived: tc_core::extras::bool_of(&tour.extras, tc_core::extras::ARCHIVED),
            finalizing: tc_core::extras::bool_of(&tour.extras, tc_core::extras::FINALIZING),
            menu: Some(tc_core::menu::Menu::shown(tour).is_some()),
            template: None,
        }
    }

    /// What the tour dialog opens with: [`TourDraft::of`]. Switching the menu on starts from an
    /// empty catalogue, so the dialog has no template to look up for it.
    pub fn for_dialog(tour: &Tour) -> TourDraft {
        TourDraft::of(tour)
    }

    pub fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            return Some(t().checks.tour_no_name);
        }
        if self.days <= 0 {
            return Some(t().checks.tour_no_days);
        }
        None
    }
}

/// What a tour made from nothing is sent as: a name, nobody yet, and the euro - with cents,
/// worth 10 000 - as its currency. It used to start with "coin", a stand-in that nearly every
/// tour renamed first thing; the euro is what most of them were renamed to, and a tour that
/// counts in something else renames it just the same.
pub fn new_tour_body(name: &str) -> serde_json::Value {
    serde_json::json!({
        "Name": name,
        "Persons": [],
        "Spendings": [],
        "Currencies": [{"_id": "EUR", "Name": "EUR", "CurrencyRate": 10_000, "WithCents": true}],
        "TourCurrencyId": "EUR",
    })
}

pub fn put_tour(tour: &Tour, draft: &TourDraft) -> Tour {
    let mut next = tour.clone();
    next.name = draft.name.trim().to_owned();
    tc_core::extras::set(
        &mut next.extras,
        tc_core::extras::DURATION,
        draft.days.into(),
    );
    tc_core::extras::set(
        &mut next.extras,
        tc_core::extras::ARCHIVED,
        draft.archived.into(),
    );
    tc_core::extras::set(
        &mut next.extras,
        tc_core::extras::FINALIZING,
        draft.finalizing.into(),
    );
    match (draft.menu, tc_core::menu::Menu::of(&next)) {
        (Some(on), Some(mut menu)) if menu.on != on => {
            menu.on = on;
            menu.put(&mut next);
        }
        // The first time: an empty catalogue for as many days as the tour lasts, filled in later
        // from the catalogue. An edit queued by an older client may still carry the template
        // it was made from, and starts from that.
        (Some(true), None) => {
            let days = u32::try_from(draft.days).unwrap_or(1);
            match &draft.template {
                Some(template) => {
                    let mut menu = template.as_template();
                    menu.set_days(days);
                    // Planned from the start, as the starter is: days added later are not.
                    menu.fill();
                    menu.put(&mut next);
                }
                None => {
                    let mut menu = tc_core::menu::Menu { on: true, ..tc_core::menu::Menu::default() };
                    menu.set_days(days);
                    menu.put(&mut next);
                }
            }
        }
        _ => {}
    }
    next
}

/// A tour as the start of the next trip - see the list's "copy without expenses": the menu's
/// plan and catalogue stay, what was bought and by whom goes. Left in, the new trip opened
/// with last year's potatoes bought, and pointing at expenses the copy does not have.
pub fn for_next_trip(tour: &Tour) -> Tour {
    let mut next = tour.clone();
    if let Some(mut menu) = tc_core::menu::Menu::of(&next) {
        // And the shopping's own lines - the taxi was this trip's.
        if !menu.purchases.is_empty() || !menu.extras.is_empty() {
            menu.purchases.clear();
            menu.extras.clear();
            menu.put(&mut next);
        }
    }
    next
}

/// Something done to the menu, as the queue records it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum MenuEdit {
    /// Dishes on meals: one, or the same meal on every day.
    Meals(Vec<tc_core::menu::Slot>),
    Days(u32),
    /// Who buys and pays for these products - one, or a whole place's at once; `None` -
    /// nobody yet.
    Buyer { products: Vec<String>, who: Option<String> },
    /// Where these products are bought - "Lidl" - or "" for their places in the catalogue.
    BuyAt { products: Vec<String>, place: String },
    Bought { product: String, bought: bool },
    /// Bought, or not, for these days of the plan only - see `Menu::set_bought_on`.
    BoughtOn { product: String, days: Vec<u32>, bought: bool },
    /// A dish added or changed - its name, its meals, what goes into it.
    PutDish(tc_core::menu::Dish),
    RemoveDish(String),
    PutProduct(tc_core::menu::Product),
    /// A line of the shopping's own - "book the taxi" - added or changed, or taken off.
    PutExtra(tc_core::menu::Extra),
    RemoveExtra(String),
    /// Only if nothing uses it - see `Menu::remove_product`.
    RemoveProduct(String),
    /// What is bought every day, whatever is cooked.
    Daily(Vec<tc_core::menu::Ingredient>),
    /// The meal the trip starts with on its first day, and ends with on its last.
    Arrive(tc_core::menu::Meal),
    Leave(tc_core::menu::Meal),
    /// The first day's date, "2026-11-13"; `None` - days by number.
    Start(Option<String>),
    /// A place added or renamed.
    PutPlace(tc_core::menu::Place),
    /// Only if nothing is bought there - see `Menu::remove_place`.
    RemovePlace(String),
    /// Several at once, in order: a product saved with a new place is the place and then the
    /// product, and must not be half of that.
    All(Vec<MenuEdit>),
    /// The template's catalogue in place of this menu's - see `Menu::take_catalogue`. The
    /// template itself travels in the edit, as it was when the reader took it.
    TakeTemplate(tc_core::menu::Menu),
    /// A dish copied, next to the original - see `Menu::copy_dish`.
    CopyDish { from: String, id: String, name: String },
    /// A word for a day - "arrival" - or none.
    DayNote { day: u32, note: String },
    /// What expenses from the shopping are filed under - "Shopping" - or "" for the default.
    ExpenseCategory(String),
    /// A word for whoever buys a product - "Perlenbacher Gold, at Lidl" - or "" for none.
    Note { product: String, note: String },
    /// Some of a product split off as a line of its own - see `Purchase::splits`.
    SplitOff { product: String, split: tc_core::menu::Split },
    /// One thing about a split-off line.
    SplitChange { product: String, id: String, change: SplitChange },
    /// A split-off line taken away: its amount goes back to the rest. Its expense stays.
    RemoveSplit { product: String, id: String },
    /// A way of cooking added or changed - the grill and what it takes each time.
    PutMethod(tc_core::menu::Method),
    /// A way of cooking taken away, and out of the dishes cooked so.
    RemoveMethod(String),
    /// The rest taken away: the last split-off line becomes the purchase - see
    /// `Purchase::drop_rest`.
    DropRest { product: String },
}

/// What changes about a split-off line: one thing at a time, so that two people - one
/// ticking it, the other taking it over - do not undo each other.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SplitChange {
    Who(Option<String>),
    /// "" - the product's place in the menu.
    Place(String),
    Amount(f64),
    Bought(bool),
    Note(String),
}

/// The tour with its menu edited. A tour whose menu is gone has nothing to edit.
pub fn put_menu(tour: &Tour, change: &MenuEdit) -> Tour {
    let Some(mut menu) = tc_core::menu::Menu::of(tour) else {
        return tour.clone();
    };
    edit_menu(&mut menu, change);
    let mut next = tour.clone();
    menu.put(&mut next);
    // The menu's days are the trip's: a day added to the plan is a day more for "per day" on
    // Stats. Not the other way round - the tour's length is changed in its dialog, and a
    // plan a day short of it is the group's choice.
    if let MenuEdit::Days(days) = change {
        tc_core::extras::set(&mut next.extras, tc_core::extras::DURATION, (*days).into());
    }
    next
}

fn edit_menu(menu: &mut tc_core::menu::Menu, change: &MenuEdit) {
    match change {
        MenuEdit::Meals(slots) => {
            for slot in slots {
                menu.set(slot.clone());
            }
        }
        MenuEdit::Days(days) => menu.set_days(*days),
        MenuEdit::Buyer { products, who } => {
            for product in products {
                menu.purchase_mut(product).who = who.clone();
            }
        }
        MenuEdit::BuyAt { products, place } => menu.set_bought_at(products, place),
        MenuEdit::Bought { product, bought } => {
            let p = menu.purchase_mut(product);
            p.bought = *bought;
            // Not bought at all: nor for any day. The expenses stay.
            if !*bought {
                p.bought_days.clear();
            }
        }
        MenuEdit::BoughtOn { product, days, bought } => menu.set_bought_on(product, days, *bought),
        MenuEdit::PutDish(dish) => menu.put_dish(dish.clone()),
        MenuEdit::RemoveDish(id) => menu.remove_dish(id),
        MenuEdit::PutProduct(product) => menu.put_product(product.clone()),
        MenuEdit::RemoveProduct(id) => menu.remove_product(id),
        MenuEdit::Daily(items) => menu.daily = items.clone(),
        MenuEdit::Arrive(meal) => menu.arrive(*meal),
        MenuEdit::Leave(meal) => menu.leave(*meal),
        MenuEdit::Start(date) => menu.start = date.clone(),
        MenuEdit::PutPlace(place) => menu.put_place(place.clone()),
        MenuEdit::RemovePlace(id) => menu.remove_place(id),
        MenuEdit::PutExtra(extra) => menu.put_extra(extra.clone()),
        MenuEdit::RemoveExtra(id) => menu.remove_extra(id),
        MenuEdit::All(changes) => {
            for change in changes {
                edit_menu(menu, change);
            }
        }
        MenuEdit::CopyDish { from, id, name } => menu.copy_dish(from, id, name),
        MenuEdit::DayNote { day, note } => menu.set_day_note(*day, note),
        MenuEdit::ExpenseCategory(root) => {
            let root = root.trim();
            menu.expense_category = (!root.is_empty()).then(|| root.to_owned());
        }
        MenuEdit::Note { product, note } => {
            let note = note.trim();
            menu.purchase_mut(product).note = (!note.is_empty()).then(|| note.to_owned());
        }
        MenuEdit::SplitOff { product, split } => {
            let p = menu.purchase_mut(product);
            // Replayed, the same line is not split off twice.
            if p.split(&split.id).is_none() {
                p.splits.push(split.clone());
            }
        }
        MenuEdit::SplitChange { product, id, change } => {
            let Some(s) = menu.purchase_mut(product).split_mut(id) else { return };
            let text = |t: &str| Some(t.trim().to_owned()).filter(|t| !t.is_empty());
            match change {
                SplitChange::Who(who) => s.who = who.clone(),
                SplitChange::Place(place) => s.place = text(place),
                SplitChange::Amount(amount) => s.amount = amount.max(0.0),
                SplitChange::Bought(bought) => s.bought = *bought,
                SplitChange::Note(note) => s.note = text(note),
            }
        }
        MenuEdit::RemoveSplit { product, id } => menu.purchase_mut(product).splits.retain(|s| s.id != *id),
        MenuEdit::DropRest { product } => menu.purchase_mut(product).drop_rest(),
        MenuEdit::PutMethod(method) => menu.put_method(method.clone()),
        MenuEdit::RemoveMethod(id) => menu.remove_method(id),
        MenuEdit::TakeTemplate(template) => {
            menu.take_catalogue(template);
            // Meals whose dish the template has not got are planned again from its dishes.
            menu.fill();
        }
    }
}

/// What the currencies dialog collects.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct CurrencyDraft {
    pub id: String,
    pub name: String,
    /// What one unit is worth on any scale you like - only the ratio matters. The dialog shows
    /// it as a rate against another currency and chooses the scale itself (`rates::room`).
    pub rate: i64,
    /// Amounts are hundredths, read and written with a decimal part. See `tc_core::units`.
    #[serde(default)]
    pub cents: bool,
    /// A new currency whose cents nobody has chosen yet: they follow its worth
    /// (`tc_core::units::cents_by_default`) until somebody ticks or unticks the box.
    #[serde(default)]
    pub cents_auto: bool,
    /// Switching cents on: fold this currency's "EURc" into it.
    #[serde(default)]
    pub absorb: bool,
}

impl CurrencyDraft {
    pub fn of(c: &tc_core::Currency) -> CurrencyDraft {
        CurrencyDraft {
            id: c.id.as_str().to_owned(),
            name: c.name.clone(),
            rate: c.rate,
            cents: c.with_cents(),
            cents_auto: false,
            absorb: false,
        }
    }

    /// A row for a currency to be added: cents decided by its worth until somebody decides.
    /// Worth 10 000 to start: a currency added as the cheapest leaves room for the others to
    /// come out to four figures and, with cents, two zeros after them - a mark or a lev at
    /// sixty times the dinar is 601 100 - without "today's rate" having to offer to multiply.
    pub fn blank() -> CurrencyDraft {
        CurrencyDraft {
            rate: 10_000,
            cents_auto: true,
            ..Default::default()
        }
    }

    /// Whether this currency will have cents: what was chosen, or - for a new one nobody
    /// has decided about - what its worth against the others suggests.
    pub fn effective_cents(&self, all: &[CurrencyDraft]) -> bool {
        if !self.cents_auto {
            return self.cents;
        }
        let others: Vec<i64> = all
            .iter()
            .filter(|c| !c.is_blank() && !std::ptr::eq(*c, self))
            .map(|c| c.rate)
            .collect();
        tc_core::units::cents_by_default(self.rate, &self.name, &others)
    }

    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty()
    }

    /// A row for a currency being added, not one of the tour's: no id yet.
    pub fn is_new(&self) -> bool {
        self.id.is_empty()
    }

    /// The empty row at the end of the dialog, for the next currency - not one of the tour's
    /// whose name is being retyped, which is still that currency.
    pub fn is_spare(&self) -> bool {
        self.is_new() && self.is_blank()
    }
}

/// Row `at` of the currencies dialog renamed to `text`, and the list kept ending in exactly
/// one empty row for the next currency.
///
/// A new currency named for the first time starts level with the reference (`level_with`)
/// until it is given a rate. One of the tour's own keeps its worth and its place whatever its
/// name goes through: renaming it on a phone means clearing the box and typing again, and
/// the empty moment used to be read as "gone" - the last row was dropped as a spare blank,
/// and retyped it came back as a new currency at the default worth, its expenses converted
/// away on save and every rate against it off by a hundred.
pub fn rename_row(rows: &mut Vec<CurrencyDraft>, at: usize, text: String, level_with: Option<i64>) {
    if let Some(row) = rows.get_mut(at) {
        if row.is_spare() {
            if let Some(w) = level_with {
                row.rate = w;
            }
        }
        row.name = text;
    }
    while rows.last().is_some_and(CurrencyDraft::is_spare) {
        rows.pop();
    }
    rows.push(CurrencyDraft::blank());
}

/// Why this set of currencies cannot be saved, if it cannot.
///
/// The rate ends up as a divisor, and two currencies with one name are two things nobody
/// can tell apart afterwards. The C# says the same two things in the same words.
pub fn currency_problems(kept: &[CurrencyDraft]) -> Vec<String> {
    let mut problems = Vec::new();
    if kept.is_empty() {
        problems.push(t().checks.no_currency.to_owned());
        return problems;
    }
    // One of the tour's own, its name cleared and not typed again: removing it is what ✕ is
    // for - saved like this it went, its expenses converted, on the strength of an empty box.
    if kept.iter().any(|c| c.is_blank()) {
        problems.push(t().checks.currency_no_name.to_owned());
    }
    for c in kept.iter().filter(|c| c.rate <= 0) {
        problems.push((t().checks.rate_zero)(c.name.trim()));
    }
    for (i, c) in kept.iter().enumerate() {
        let name = c.name.trim();
        if !name.is_empty() && kept[..i].iter().any(|other| other.name.trim() == name) {
            problems.push((t().checks.duplicate_currency)(name));
        }
    }
    problems
}

/// The tour with these currencies, and this one as the main.
///
/// Ids are kept through a rename on purpose: an expense is matched to its currency by id, so
/// keeping it is what lets a currency be renamed without re-reading old expenses in another.
pub fn put_currencies(tour: &Tour, kept: &[CurrencyDraft], main: &str) -> Tour {
    // A plan that cannot be carried out was refused by the dialog before it got here; a
    // queued one replayed against a tour that has since changed leaves the tour as it is.
    plan_currencies(tour, kept, main).tour
}

/// Gives every currency being added its id now, when the edit is recorded: the ISO code when
/// its name is one and it is free, a fresh id otherwise.
///
/// Decided when the edit is carried out, a save that reached the server but whose answer was
/// lost was replayed as a second addition - the `EUR` taken by the first, the second got a
/// random id, and the tour had two euros. The same reason spendings get theirs up front.
pub fn settle_new_ids(tour: &Tour, kept: &mut [CurrencyDraft]) {
    let mut taken: Vec<String> = tour
        .currencies
        .iter()
        .map(|c| c.id.as_str().to_owned())
        .chain(kept.iter().map(|c| c.id.clone()).filter(|id| !id.is_empty()))
        .collect();
    for c in kept.iter_mut().filter(|c| c.id.is_empty()) {
        let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
        c.id = crate::rates::id_for_new(&c.name, &refs).unwrap_or_else(new_id);
        taken.push(c.id.clone());
    }
}

/// What saving the currencies dialog will do, worked out before it is done - so the dialog
/// can say it, and refuse what cannot be done.
#[derive(Clone, Debug)]
pub struct CurrencyPlan {
    pub tour: Tour,
    /// A removed currency's expenses, moved into another: (from, into, how many).
    pub moved: Vec<(String, String, usize)>,
    /// Expenses with cents rounded to whole units by switching a currency's cents off.
    pub rounded: usize,
    /// An "EURc" folded into its currency: (the EURc, the currency, how many expenses).
    pub absorbed: Vec<(String, String, usize)>,
}

/// The tour with these currencies, and this one as the main.
///
/// In this order, each step on what the last one left:
///
/// 1. a currency that is gone takes its expenses into the cheapest one left, at the worths
///    the tour had **before** this edit - they used to be read, silently, in the main
///    currency instead. Before, not after: the dialog may have rescaled every worth ("today's
///    rate" multiplying by 10, or a dinar retyped from 100 to 1 000), and the removed
///    currency's worth is only known on the old scale - read against a new one, a 410-dinar
///    coffee came out at 41;
/// 2. names and worths as the dialog has them; a new currency starts with the cents it was
///    given, and has nothing to convert;
/// 3. a currency whose cents were switched has its expenses and the worths rescaled
///    (`tc_core::units::switch_cents`), which keeps every figure;
/// 4. an "EURc" beside a euro that now has cents of its own is folded into it.
pub fn plan_currencies(
    tour: &Tour,
    kept: &[CurrencyDraft],
    main: &str,
) -> CurrencyPlan {
    use tc_core::units::{cents_sibling, cheapest, move_spendings, switch_cents};
    let mut next = tour.clone();
    let mut plan = CurrencyPlan {
        tour: Tour { spendings: Vec::new(), persons: Vec::new(), ..tour.clone() },
        moved: Vec::new(),
        rounded: 0,
        absorbed: Vec::new(),
    };

    // 1. What is gone, and had expenses in it - on the tour's own worths, one scale.
    let gone: Vec<tc_core::Currency> = tour
        .currencies
        .iter()
        .filter(|old| !kept.iter().any(|c| c.id == old.id.as_str()))
        .cloned()
        .collect();
    let mut orphans: Vec<tc_core::Currency> = Vec::new();
    for old in gone {
        if !next.spendings.iter().any(|s| s.currency.id == old.id) {
            continue;
        }
        // Money into money: of what is left, the cheapest currency that is a currency - chips
        // cheaper than the dinar are not where a removed euro's expenses belong. Only when
        // nothing left is recognisable, the cheapest of whatever there is.
        let left: Vec<&tc_core::Currency> = next
            .currencies
            .iter()
            .filter(|c| c.id != old.id && kept.iter().any(|k| k.id == c.id.as_str()))
            .collect();
        let money: Vec<&&tc_core::Currency> = left
            .iter()
            .filter(|c| !crate::rates::units_of(c.id.as_str(), &c.name).is_empty())
            .collect();
        let into = money
            .iter()
            .min_by_key(|c| c.rate)
            .map(|c| (**c).clone())
            .or_else(|| left.iter().min_by_key(|c| c.rate).map(|c| (*c).clone()));
        match into {
            Some(into) => {
                let n = move_spendings(&mut next, &old.id, &into.id);
                plan.moved.push((old.name.clone(), into.name.clone(), n));
            }
            // Nothing of the old tour is kept - only new currencies: see after step 2.
            None => orphans.push(old),
        }
    }

    // 2. What is kept, as named and worth now - cents as they were, for the moment. A new
    // currency named by its code gets the code as its id (`rates::id_for_new`).
    let mut new_ids: Vec<tc_core::CurrencyId> = Vec::new();
    next.currencies = kept
        .iter()
        .map(|c| {
            // Whatever else the stored currency carried travels on: the one being edited is
            // found by id, and a currency the tour has never seen starts empty.
            let mut fresh = tour
                .currencies
                .iter()
                .find(|old| old.id.as_str() == c.id)
                .cloned()
                .unwrap_or_else(|| {
                    let taken: Vec<&str> = tour
                        .currencies
                        .iter()
                        .map(|x| x.id.as_str())
                        .chain(new_ids.iter().map(|x| x.as_str()))
                        .collect();
                    // Settled when the edit was recorded (`settle_new_ids`), so a replay finds
                    // the currency it added; an edit queued before that is settled here.
                    let id = if c.id.is_empty() {
                        crate::rates::id_for_new(&c.name, &taken).unwrap_or_else(new_id)
                    } else {
                        c.id.clone()
                    };
                    let mut new = tc_core::Currency {
                        id: tc_core::CurrencyId::new(id),
                        name: String::new(),
                        rate: 10_000,
                        extras: Default::default(),
                    };
                    new.set_with_cents(c.effective_cents(kept));
                    new_ids.push(new.id.clone());
                    new
                });
            fresh.name = c.name.trim().to_owned();
            fresh.rate = c.rate;
            fresh
        })
        .collect();

    // Every old currency replaced by new ones at once: there is no old worth to go by on the
    // other side, so the new one's is taken as it is - the best there is.
    for old in orphans {
        let Some(into) = cheapest(&next, None).cloned() else { continue };
        next.currencies.push(old.clone());
        let n = move_spendings(&mut next, &old.id, &into.id);
        next.currencies.retain(|c| c.id != old.id);
        plan.moved.push((old.name.clone(), into.name.clone(), n));
    }

    // 3. Cents switched on or off where there were already expenses to convert.
    for c in kept {
        let id = tc_core::CurrencyId::new(c.id.clone());
        if c.id.is_empty() || new_ids.contains(&id) {
            continue;
        }
        let done = switch_cents(&mut next, &id, c.cents);
        plan.rounded += done.rounded;
    }

    // 4. An EURc beside a euro that now counts cents itself.
    for c in kept.iter().filter(|c| c.cents && c.absorb) {
        let id = tc_core::CurrencyId::new(c.id.clone());
        let Some(sibling) = cents_sibling(&next, &id).cloned() else { continue };
        let n = move_spendings(&mut next, &sibling.id, &id);
        next.currencies.retain(|x| x.id != sibling.id);
        let into = next.currencies.iter().find(|x| x.id == id).map(|x| x.name.clone()).unwrap_or_default();
        plan.absorbed.push((sibling.name.clone(), into, n));
    }

    let main = next
        .currencies
        .iter()
        .find(|c| c.id.as_str() == main)
        .or_else(|| next.currencies.first())
        .map(|c| c.id.clone());
    if let Some(id) = main {
        next.current_currency = id;
    }
    // A settlement worked out in the old rates is not one in the new ones.
    next.spendings.retain(|s| s.kind != Kind::Planned);
    plan.tour = next;
    plan
}

/// A suggested payment, recorded as having happened.
///
/// It becomes an ordinary spending from one person to one other, with **no category** -
/// which is what makes it a payback and not money spent on the tour, in the arithmetic and
/// in every total the app shows.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PaymentDraft {
    pub id: Option<SpendingId>,
    /// As on [`SpendingDraft::entered_at`].
    #[serde(default)]
    pub entered_at: Option<String>,
    pub description: String,
    pub amount: Cents,
    pub currency_id: String,
    pub from: PersonId,
    pub to: PersonId,
    /// As on [`SpendingDraft::in_cents`].
    #[serde(default)]
    pub in_cents: Option<bool>,
}

impl PaymentDraft {
    pub fn of(t: &tc_core::Transfer) -> PaymentDraft {
        PaymentDraft {
            entered_at: None,
            id: None,
            description: t.description.clone(),
            amount: t.amount,
            currency_id: t.currency.id.as_str().to_owned(),
            from: t.from.clone(),
            to: t.to.clone(),
            in_cents: Some(t.currency.with_cents()),
        }
    }
}

pub fn record_payment(tour: &Tour, draft: &PaymentDraft) -> Tour {
    let mut next = tour.clone();
    // The suggested payments are worked out afresh from the real ones, so the old set goes.
    next.spendings.retain(|s| s.kind != Kind::Planned);

    let id = draft
        .id
        .clone()
        .unwrap_or_else(|| SpendingId::new(new_id()));
    if next.spendings.iter().any(|s| s.id == id) {
        return next;
    }

    let currency = tour
        .currencies
        .iter()
        .find(|c| c.id.as_str() == draft.currency_id)
        .unwrap_or_else(|| tour.currency())
        .clone();

    let mut payment = Spending {
        id,
        description: draft.description.clone(),
        category: String::new(),
        amount: in_units_now(draft.amount, draft.in_cents, tour, &currency.id),
        currency,
        from: draft.from.clone(),
        split: Split::Equally(vec![draft.to.clone()]),
        remembered_split: None,
        kind: Kind::Real,
        extras: Default::default(),
    };
    let at = draft.entered_at.clone().unwrap_or_else(now);
    date_new(&mut payment, at.get(..10).unwrap_or_default(), Some(&at));
    // The colour the app marks a recorded payment with: green for one it suggested between
    // two people, grey for a family one.
    let colour = if draft.description.starts_with('X') {
        "lightgreen"
    } else {
        "lightgray"
    };
    set_colour(&mut payment, colour);

    next.spendings.push(payment);
    next
}

#[cfg(test)]
mod split_tests {
    use super::*;

    fn tour() -> Tour {
        Tour::from_json(include_str!("../../../fixtures/zscph2y.tour.json")).expect("fixture")
    }

    /// Built by hand: `SpendingDraft::new` asks the browser for today's date.
    fn partial(t: &Tour) -> SpendingDraft {
        SpendingDraft {
            entered_at: None,
            id: Some(SpendingId::new("split-test")),
            description: "for some".into(),
            category: "Еда".into(),
            amount: Cents(1000),
            from: t.persons[0].id.clone(),
            everyone: false,
            to: t.persons.iter().take(3).map(|p| p.id.clone()).collect(),
            by_weight: true,
            date: "2021-08-14".into(),
            colour: String::new(),
            currency_id: t.currency().id.as_str().to_owned(),
            editing: false,
            in_cents: None,
            on_behalf: false,
            purchases: Vec::new(),
            days_of: Vec::new(),
            splits: Vec::new(),
        }
    }

    fn written(t: &Tour) -> serde_json::Value {
        let json: serde_json::Value = serde_json::from_str(&t.to_json().unwrap()).unwrap();
        json["Spendings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["GUID"] == "split-test")
            .unwrap()
            .clone()
    }

    /// A new expense for some of the people is shared by weight, as in the app - and is
    /// written with the flag the app reads that from.
    #[test]
    fn a_partial_split_is_by_weight_unless_asked() {
        let t = tour();
        let next = put_spending(&t, &partial(&t));
        assert!(matches!(
            next.spendings.iter().find(|s| s.id.as_str() == "split-test").unwrap().split,
            Split::ByWeight(_)
        ));
        assert_eq!(written(&next)["IsPartialWeighted"], true);

        let mut equal = partial(&t);
        equal.by_weight = false;
        let next = put_spending(&t, &equal);
        assert_eq!(written(&next)["IsPartialWeighted"], false);
    }

    /// Opening an expense and saving it keeps how it was divided, both ways - and through
    /// "everyone" and back.
    #[test]
    fn an_edit_keeps_the_way_it_was_divided() {
        let t = tour();
        for by_weight in [true, false] {
            let mut d = partial(&t);
            d.by_weight = by_weight;
            let once = put_spending(&t, &d);
            let s = once.spendings.iter().find(|s| s.id.as_str() == "split-test").unwrap();
            let again = SpendingDraft::of(s);
            assert_eq!(again.by_weight, by_weight);

            let mut all = again.clone();
            all.everyone = true;
            let everyone = put_spending(&once, &all);
            let s = everyone.spendings.iter().find(|s| s.id.as_str() == "split-test").unwrap();
            let back = SpendingDraft::of(s);
            assert!(back.everyone);
            assert_eq!(back.by_weight, by_weight, "remembered through everyone");
            assert_eq!(written(&everyone)["IsPartialWeighted"], by_weight);
        }
    }

    /// Saving an old expense - dated only by when it was created - keeps its time of day.
    #[test]
    fn a_saved_expense_keeps_its_time_of_day() {
        let t = tour();
        let mut s = t.spendings.iter().find(|s| s.kind == Kind::Real).unwrap().clone();
        tc_core::extras::remove(&mut s.extras, SPENDING_DATE);
        tc_core::extras::set(&mut s.extras, "DateCreated", "2021-08-17T11:39:04Z".into());
        set_date(&mut s, "2021-08-17");
        assert_eq!(s.when(), Some("2021-08-17T11:39:04Z"));
        set_date(&mut s, "2021-08-18");
        assert_eq!(s.when(), Some("2021-08-18T11:39:04Z"));
    }

    /// An edit queued before the choice existed reads as by weight.
    #[test]
    fn an_old_queued_draft_is_by_weight() {
        let t = tour();
        let mut value = serde_json::to_value(partial(&t)).unwrap();
        value.as_object_mut().unwrap().remove("by_weight");
        let d: SpendingDraft = serde_json::from_value(value).unwrap();
        assert!(d.by_weight);
    }

    /// A new expense is dated by the day chosen and the time it was entered - not midnight,
    /// which showed "00:00" on each and left a day's expenses in no order. Entered offline at
    /// 10:00, it says 10:00 when the queue carries it out at the 18:00 sync (the test clock
    /// says 15:00). An edit keeps the time the expense had, whatever the clock says.
    #[test]
    fn a_new_expense_carries_the_time_it_was_entered() {
        let t = tour();
        let mut draft = partial(&t);
        draft.date = "2026-09-05".to_owned();
        let added = put_spending(&t, &draft);
        let id = draft.id.clone().unwrap();
        let stamp = |tour: &Tour| tour.spendings.iter().find(|s| s.id == id).and_then(|s| s.when()).map(str::to_owned);
        assert_eq!(stamp(&added).as_deref(), Some("2026-09-05T15:00:00"), "no stamp: the clock");

        draft.entered_at = Some("2026-09-04T10:00:00".to_owned());
        let offline = put_spending(&t, &draft);
        assert_eq!(stamp(&offline).as_deref(), Some("2026-09-05T10:00:00"), "the day chosen, the time entered");

        let mut edit = SpendingDraft::of(offline.spendings.iter().find(|s| s.id == id).unwrap());
        edit.date = "2026-09-06".to_owned();
        let edited = put_spending(&offline, &edit);
        assert_eq!(stamp(&edited).as_deref(), Some("2026-09-06T10:00:00"), "an edit keeps the time");
    }
}

#[cfg(test)]
mod currency_tests {
    use super::*;

    /// A tour in dinars with euros and euro cents, as the tours of 2025-2026 are.
    fn tour() -> Tour {
        let json = serde_json::json!({
            "Id": "t", "Name": "t", "Persons": [{"GUID": "p", "Name": "P", "Weight": 100}],
            "Currencies": [
                {"_id": "RSD", "Name": "RSD", "CurrencyRate": 1000},
                {"_id": "EUR", "Name": "EUR", "CurrencyRate": 117000},
                {"_id": "EURc", "Name": "EURc", "CurrencyRate": 1170}
            ],
            "TourCurrencyId": "RSD",
            "Spendings": [
                {"GUID": "a", "Description": "dinner", "Type": "Food", "AmountInCents": 12,
                 "FromGuid": "p", "ToAll": true, "ToGuid": [],
                 "Currency": {"_id": "EUR", "Name": "EUR", "CurrencyRate": 117000}},
                {"GUID": "b", "Description": "coffee", "Type": "Food", "AmountInCents": 350,
                 "FromGuid": "p", "ToAll": true, "ToGuid": [],
                 "Currency": {"_id": "EURc", "Name": "EURc", "CurrencyRate": 1170}}
            ]
        });
        Tour::from_json(&json.to_string()).expect("tour")
    }

    fn drafts(t: &Tour) -> Vec<CurrencyDraft> {
        t.currencies.iter().map(CurrencyDraft::of).collect()
    }

    fn in_dinars(t: &Tour) -> Vec<Cents> {
        t.spendings.iter().map(|s| t.convert(s.amount, &s.currency)).collect()
    }

    /// An edit of 12 whole euros waited in the queue while somebody gave the euro cents: it
    /// lands as 12,00 €, not 0,12 €. And the other way round.
    #[test]
    fn a_queued_amount_follows_a_switch_of_cents() {
        let t = tour(); // EUR without cents
        let mut draft = SpendingDraft::of(&t.spendings[0]); // 12 EUR
        draft.in_cents = Some(false);
        let mut with_cents = t.clone();
        tc_core::units::switch_cents(&mut with_cents, &tc_core::CurrencyId::new("EUR"), true);
        assert_eq!(put_spending(&with_cents, &draft).spendings[0].amount, Cents(1200));
        // Recorded in hundredths, applied where the euro has none any more.
        draft.amount = Cents(1250);
        draft.in_cents = Some(true);
        assert_eq!(put_spending(&t, &draft).spendings[0].amount, Cents(13));
        // Queued before this was recorded: as it is.
        draft.in_cents = None;
        assert_eq!(put_spending(&with_cents, &draft).spendings[0].amount, Cents(1250));
    }

    /// A save whose answer was lost is replayed: the euro it added is found, not added again.
    #[test]
    fn a_replayed_addition_adds_one_currency() {
        let t = tour();
        let mut kept = drafts(&t);
        kept.retain(|c| c.id != "EUR");
        kept.push(CurrencyDraft { name: "EUR".into(), rate: 117_500, ..CurrencyDraft::blank() });
        settle_new_ids(&t, &mut kept);
        assert!(kept.iter().all(|c| !c.id.is_empty()), "every currency has its id before it is saved");
        let once = put_currencies(&t, &kept, "RSD");
        let twice = put_currencies(&once, &kept, "RSD");
        let euros = twice.currencies.iter().filter(|c| c.name == "EUR").count();
        assert_eq!(euros, 1, "{:?}", twice.currencies.iter().map(|c| c.id.as_str()).collect::<Vec<_>>());
    }

    /// Renaming the last currency by clearing its box and typing again: it is still the same
    /// currency, with its worth - not dropped, not re-added at the default.
    #[test]
    fn a_currency_renamed_through_an_empty_box_is_kept() {
        let t = tour(); // RSD 1000, EUR 117000, EURc 1170
        let mut rows = drafts(&t);
        rows.push(CurrencyDraft::blank());
        rename_row(&mut rows, 2, String::new(), Some(1000));
        assert_eq!(rows.len(), 4, "the emptied EURc stays, and one blank row after it");
        assert_eq!((rows[2].id.as_str(), rows[2].rate), ("EURc", 1170));
        rename_row(&mut rows, 2, "Cent".into(), Some(1000));
        assert_eq!((rows[2].id.as_str(), rows[2].name.as_str(), rows[2].rate), ("EURc", "Cent", 1170));
        assert!(rows[3].is_new() && rows[3].is_blank() && rows.len() == 4);
        // A new one is named: level with the reference, and a blank row follows.
        rename_row(&mut rows, 3, "PLN".into(), Some(1000));
        assert_eq!((rows[3].rate, rows.len()), (1000, 5));
        // Cleared again, a new one is just a spare blank.
        rename_row(&mut rows, 3, String::new(), Some(1000));
        assert_eq!(rows.len(), 4);
    }

    /// A new tour counts in euros, with cents: 3,50 € can be written from the first expense.
    #[test]
    fn a_new_tour_is_in_euros() {
        let t = Tour::from_json(&new_tour_body("Trip").to_string()).expect("a tour");
        assert_eq!(t.currency().id.as_str(), "EUR");
        assert_eq!(t.currencies.len(), 1);
        assert!(t.currency().with_cents());
        assert_eq!(t.currency().rate, 10_000);
    }

    /// A currency of the tour with its name cleared is not saved away: the dialog says so.
    #[test]
    fn a_currency_left_without_a_name_is_not_removed() {
        let t = tour();
        let mut kept = drafts(&t);
        kept[2].name.clear(); // the EURc, its box emptied
        assert!(!currency_problems(&kept).is_empty());
        assert!(!kept[2].is_spare(), "still that currency");
        assert!(CurrencyDraft::blank().is_spare());
    }

    /// Chips cheaper than the dinar: a removed euro's expenses still go into dinars.
    #[test]
    fn a_removed_currency_goes_into_money_not_chips() {
        let mut t = tour();
        t.currencies.push(tc_core::Currency {
            id: tc_core::CurrencyId::new("chips"),
            name: "Chips".into(),
            rate: 1,
            extras: Default::default(),
        });
        let mut kept = drafts(&t);
        kept.retain(|c| c.id != "EUR");
        let plan = plan_currencies(&t, &kept, "RSD");
        assert_eq!(plan.moved, vec![("EUR".to_owned(), "RSD".to_owned(), 1)]);
    }

    /// Every worth multiplied by ten ("today's rate") and the EURc removed, in one save: the
    /// coffee in EURc is still 410 dinars, not 41.
    #[test]
    fn removing_a_currency_while_rescaling_keeps_its_expenses() {
        let t = tour();
        let before = in_dinars(&t);
        let mut kept = drafts(&t);
        kept.retain(|c| c.id != "EURc");
        for c in kept.iter_mut() {
            c.rate *= 10;
        }
        let plan = plan_currencies(&t, &kept, "RSD");
        assert_eq!(in_dinars(&plan.tour), before);
        assert_eq!(plan.moved, vec![("EURc".to_owned(), "RSD".to_owned(), 1)]);
    }

    #[test]
    fn a_new_currency_named_by_its_code_is_keyed_by_it() {
        let t = tour();
        let mut kept = drafts(&t);
        for (name, rate) in [("bam", 60_000), ("Eur", 117_000), ("Chips", 5)] {
            kept.push(CurrencyDraft { name: name.into(), rate, ..CurrencyDraft::blank() });
        }
        let ids: Vec<String> = plan_currencies(&t, &kept, "RSD")
            .tour
            .currencies
            .iter()
            .map(|c| c.id.as_str().to_owned())
            .collect();
        assert_eq!(&ids[..4], ["RSD", "EUR", "EURc", "BAM"]);
        // EUR is taken; chips are no code: both get an id of the usual kind.
        assert!(ids[4] != "EUR" && ids[4].len() == 7, "{ids:?}");
        assert!(ids[5].len() == 7, "{ids:?}");
    }

    #[test]
    fn giving_eur_cents_and_folding_eurc_in_keeps_every_figure() {
        let t = tour();
        let before = in_dinars(&t);
        let mut kept = drafts(&t);
        kept[1].cents = true;
        kept[1].absorb = true;
        let plan = plan_currencies(&t, &kept, "RSD");
        assert_eq!(plan.absorbed, vec![("EURc".to_owned(), "EUR".to_owned(), 1)]);
        assert_eq!(plan.rounded, 0);
        let after = plan.tour;
        assert_eq!(after.currencies.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["RSD", "EUR"]);
        assert!(after.currencies[1].with_cents());
        assert_eq!(after.spendings.iter().map(|s| s.amount.0).collect::<Vec<_>>(), [1200, 350]);
        assert!(after.spendings.iter().all(|s| s.currency.id.as_str() == "EUR"));
        assert_eq!(in_dinars(&after), before);
    }

    #[test]
    fn a_removed_currency_takes_its_expenses_into_the_cheapest_one_left() {
        let t = tour();
        let before = in_dinars(&t);
        let kept: Vec<CurrencyDraft> = drafts(&t).into_iter().filter(|c| c.id != "EUR").collect();
        let plan = plan_currencies(&t, &kept, "RSD");
        assert_eq!(plan.moved, vec![("EUR".to_owned(), "RSD".to_owned(), 1)]);
        assert_eq!(plan.tour.spendings[0].currency.id.as_str(), "RSD");
        assert_eq!(in_dinars(&plan.tour), before);
    }

    #[test]
    fn a_new_currency_starts_with_the_cents_its_worth_suggests() {
        let t = tour();
        let mut kept = drafts(&t);
        let mut usd = CurrencyDraft::blank();
        usd.name = "USD".into();
        usd.rate = 108000;
        kept.push(usd);
        let plan = plan_currencies(&t, &kept, "RSD");
        assert!(plan.tour.currencies.iter().find(|c| c.name == "USD").unwrap().with_cents());
    }

    #[test]
    fn a_queued_edit_from_before_cents_still_reads() {
        let old = r#"{"id":"EUR","name":"EUR","rate":117000}"#;
        let d: CurrencyDraft = serde_json::from_str(old).expect("reads");
        assert!(!d.cents && !d.cents_auto && !d.absorb);
    }
}

#[cfg(test)]
mod dependants_tests {
    use super::*;

    /// Саша pays for Валечка; Дима pays for himself.
    fn tour() -> Tour {
        let json = serde_json::json!({
            "Id": "t", "Name": "t",
            "Persons": [
                {"GUID": "sasha", "Name": "Саша", "Weight": 100},
                {"GUID": "valya", "Name": "Валечка", "Weight": 100, "ParentId": "sasha"},
                {"GUID": "dima", "Name": "Дима", "Weight": 100}
            ],
            "Spendings": []
        });
        Tour::from_json(&json.to_string()).expect("tour")
    }

    fn parent_of(t: &Tour, name: &str) -> Option<String> {
        t.persons.iter().find(|p| p.name == name).and_then(|p| p.parent.as_ref().map(|x| x.as_str().to_owned()))
    }

    #[test]
    fn new_ones_join_and_those_there_are_edited() {
        let t = tour();
        let sasha = PersonId::new("sasha");
        let mut rows = dependants_of(&t, &sasha);
        assert_eq!(rows.len(), 2, "Валечка and the spare row");
        rename_dependant(&mut rows, 1, "Петя".into());
        rows[1].weight = 60;
        rows[0].name = "Валя".into();
        settle_dependant_ids(&mut rows);
        let next = put_dependants(&t, &sasha, &rows);
        assert_eq!(parent_of(&next, "Валя").as_deref(), Some("sasha"));
        assert_eq!(parent_of(&next, "Петя").as_deref(), Some("sasha"));
        assert_eq!(next.persons.iter().find(|p| p.name == "Петя").map(|p| p.weight), Some(60));
        // Replayed: still one Петя.
        let again = put_dependants(&next, &sasha, &rows);
        assert_eq!(again.persons.iter().filter(|p| p.name == "Петя").count(), 1);
    }

    #[test]
    fn one_taken_out_pays_for_themselves_and_stays() {
        let t = tour();
        let sasha = PersonId::new("sasha");
        let next = put_dependants(&t, &sasha, &[DependantDraft::blank()]);
        assert_eq!(next.persons.len(), 3, "nobody leaves the tour");
        assert_eq!(parent_of(&next, "Валечка"), None);
    }

    #[test]
    fn only_somebody_paying_for_themselves_pays_for_others() {
        let t = tour();
        let rows = vec![DependantDraft { id: Some(PersonId::new("x")), name: "Икс".into(), weight: 100 }];
        assert_eq!(put_dependants(&t, &PersonId::new("valya"), &rows), t, "paid for by Саша");
        assert_eq!(put_dependants(&t, &PersonId::new("gone"), &rows), t, "not in the tour");
        let blank_name = vec![DependantDraft { id: Some(PersonId::new("valya")), name: " ".into(), weight: 100 }];
        assert!(!dependant_problems(&blank_name).is_empty());
    }
}

#[cfg(test)]
mod payer_tests {
    use super::*;

    /// Anna first in the list; Boris paid the latest real expense, Vera a later "X" row.
    fn tour() -> Tour {
        let json = serde_json::json!({
            "Id": "t", "Name": "t",
            "Persons": [
                {"GUID": "anna", "Name": "Anna", "Weight": 100},
                {"GUID": "boris", "Name": "Boris", "Weight": 100},
                {"GUID": "vera", "Name": "Vera", "Weight": 100}
            ],
            "Spendings": [
                {"GUID": "a", "Description": "dinner", "Type": "Food", "AmountInCents": 100,
                 "FromGuid": "anna", "ToAll": true, "ToGuid": [], "DateCreated": "2026-09-01T10:00:00Z"},
                {"GUID": "b", "Description": "taxi", "Type": "Taxi", "AmountInCents": 100,
                 "FromGuid": "boris", "ToAll": true, "ToGuid": [], "DateCreated": "2026-09-03T10:00:00Z"},
                {"GUID": "c", "Description": "X Vera -> Anna", "Type": "", "AmountInCents": 100,
                 "FromGuid": "vera", "ToAll": false, "ToGuid": ["anna"], "DateCreated": "2026-09-04T10:00:00Z"}
            ]
        });
        Tour::from_json(&json.to_string()).expect("tour")
    }

    #[test]
    fn a_new_expense_starts_from_whoever_this_device_recorded_last() {
        assert_eq!(default_payer(&tour(), Some("vera")).as_str(), "vera");
    }

    #[test]
    fn otherwise_from_whoever_paid_the_latest_real_expense() {
        assert_eq!(default_payer(&tour(), None).as_str(), "boris", "not the X row");
        assert_eq!(default_payer(&tour(), Some("gone")).as_str(), "boris", "somebody since removed");
    }

    #[test]
    fn a_tour_without_expenses_starts_from_the_first_person() {
        let mut t = tour();
        t.spendings.clear();
        assert_eq!(default_payer(&t, None).as_str(), "anna");
    }
}

#[cfg(test)]
mod together_tests {
    use super::*;

    /// Boris and Zoe are "Smiths"; Vera pays for Kid; Anna is on her own.
    fn tour() -> Tour {
        let json = serde_json::json!({
            "Id": "t", "Name": "t",
            "Persons": [
                {"GUID": "vera", "Name": "Vera", "Weight": 100},
                {"GUID": "zoe", "Name": "Zoe", "Weight": 100, "FamilyId": "Smiths"},
                {"GUID": "anna", "Name": "Anna", "Weight": 100},
                {"GUID": "kid", "Name": "Kid", "Weight": 50, "ParentId": "vera"},
                {"GUID": "boris", "Name": "Boris", "Weight": 100, "FamilyId": "Smiths"}
            ],
            "Spendings": []
        });
        Tour::from_json(&json.to_string()).expect("tour")
    }

    fn names(people: &[Person]) -> Vec<&str> {
        people.iter().map(|p| p.name.as_str()).collect()
    }

    /// As the app sorts: "together" in front of the name, so the Smiths stand side by side
    /// where "Smiths" falls among the names, and a child stays under whoever pays for them.
    #[test]
    fn people_together_stand_side_by_side() {
        assert_eq!(names(&sorted_people(&tour())), ["Anna", "Boris", "Zoe", "Vera", "Kid"]);
    }

    #[test]
    fn yo_sorts_as_ye_as_it_does_in_the_app() {
        let json = serde_json::json!({
            "Id": "t", "Name": "t", "Spendings": [],
            "Persons": [
                {"GUID": "a", "Name": "Яна", "Weight": 100},
                {"GUID": "b", "Name": "Ёжик", "Weight": 100},
                {"GUID": "c", "Name": "Женя", "Weight": 100},
                {"GUID": "d", "Name": "Егор", "Weight": 100}
            ]
        });
        let t = Tour::from_json(&json.to_string()).expect("tour");
        assert_eq!(names(&sorted_people(&t)), ["Егор", "Ёжик", "Женя", "Яна"]);
    }

    #[test]
    fn together_is_written_and_cleared() {
        let t = tour();
        let mut d = PersonDraft::of(t.person(&PersonId::new("anna")).unwrap());
        d.family = Some(" Smiths ".into());
        let t = put_person(&t, &d);
        assert_eq!(family_of(t.person(&PersonId::new("anna")).unwrap()), "Smiths");
        d.family = Some(String::new());
        let t = put_person(&t, &d);
        let anna = t.person(&PersonId::new("anna")).unwrap();
        assert!(tc_core::extras::str_of(&anna.extras, FAMILY).is_empty());
        assert!(!t.to_json().unwrap().contains("\"FamilyId\":\"\""), "cleared, not written empty");
    }

    /// An edit queued before "together" existed says nothing about it - and must not wipe
    /// a value somebody set since.
    #[test]
    fn an_older_queued_edit_leaves_together_alone() {
        let old = serde_json::json!({
            "id": "zoe", "name": "Zoe", "weight": 80, "parent": null, "editing": true
        });
        let d: PersonDraft = serde_json::from_value(old).expect("an older draft");
        assert_eq!((&d.family, d.together_first), (&None, None));
        let t = put_person(&tour(), &d);
        let zoe = t.person(&PersonId::new("zoe")).unwrap();
        assert_eq!((zoe.weight, family_of(zoe).as_str()), (80, "Smiths"));
    }

    fn first(t: &Tour, id: &str) -> bool {
        t.person(&PersonId::new(id)).unwrap().together_first()
    }

    fn draft_of(t: &Tour, id: &str) -> PersonDraft {
        PersonDraft::of(t.person(&PersonId::new(id)).unwrap())
    }

    /// Ticked in one form it holds for everybody with the text, and so does taking it off.
    #[test]
    fn the_tick_is_one_for_all_who_are_together() {
        let mut d = draft_of(&tour(), "zoe");
        d.together_first = Some(true);
        let t = put_person(&tour(), &d);
        assert!(first(&t, "zoe") && first(&t, "boris") && !first(&t, "anna"));
        let mut d = draft_of(&t, "boris");
        d.together_first = Some(false);
        let t = put_person(&t, &d);
        assert!(!first(&t, "zoe") && !first(&t, "boris"));
        assert!(!t.to_json().unwrap().contains("TogetherFirst"), "gone, not written false");
    }

    /// A text typed in another case is the same text, as it is for the order of the lists.
    #[test]
    fn the_tick_does_not_mind_the_case() {
        let mut d = draft_of(&tour(), "anna");
        d.family = Some("smiths".into());
        d.together_first = Some(true);
        let t = put_person(&tour(), &d);
        assert!(first(&t, "anna") && first(&t, "zoe") && first(&t, "boris"));
        assert!(together_first(&t, None, " SMITHS"));
    }

    /// Nobody touched the tick: a new weight leaves it, whoever joins takes it over, and
    /// whoever leaves does not carry it into another family.
    #[test]
    fn an_untouched_tick_follows_the_text() {
        let mut d = draft_of(&tour(), "zoe");
        d.together_first = Some(true);
        let t = put_person(&tour(), &d);

        let mut d = draft_of(&t, "boris");
        d.weight = 50;
        let t = put_person(&t, &d);
        assert!(first(&t, "zoe") && first(&t, "boris"));

        let mut d = draft_of(&t, "anna");
        d.family = Some("Smiths".into());
        let t = put_person(&t, &d);
        assert!(first(&t, "anna"));

        let mut d = draft_of(&t, "vera");
        d.family = Some("Browns".into());
        let t = put_person(&t, &d);
        let mut d = draft_of(&t, "anna");
        d.family = Some("Browns".into());
        let t = put_person(&t, &d);
        assert!(!first(&t, "anna") && !first(&t, "vera") && first(&t, "zoe"));

        let mut d = draft_of(&t, "zoe");
        d.family = Some(String::new());
        let t = put_person(&t, &d);
        assert!(!first(&t, "zoe") && first(&t, "boris"));
    }

    /// "Vices" set, then back to "by weight": stored as a bool, then gone - not left as
    /// `null` or `false` for the weight to be ignored by. An older queued edit, without the
    /// field, leaves it as it is.
    #[test]
    fn vices_are_written_cleared_and_left_alone() {
        let anna = PersonId::new("anna");
        let t = tour();
        let mut d = PersonDraft::of(t.person(&anna).unwrap());
        assert_eq!(d.vices, Some(Vices::ByWeight));
        d.vices = Some(Vices::No);
        let t = put_person(&t, &d);
        assert_eq!(t.person(&anna).unwrap().vices_set(), Some(false));
        let mut older = d.clone();
        older.vices = None;
        let t = put_person(&t, &older);
        assert_eq!(t.person(&anna).unwrap().vices_set(), Some(false));
        d.vices = Some(Vices::ByWeight);
        let t = put_person(&t, &d);
        assert_eq!(t.person(&anna).unwrap().vices_set(), None);
        assert!(!t.to_json().unwrap().contains("Vices"));
    }
}
