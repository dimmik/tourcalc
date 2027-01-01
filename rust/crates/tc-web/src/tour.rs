//! One tour: the header figures, the settlement, and the two lists that can be edited.
//!
//! **The arithmetic happens here, in the browser.** The server sends the tour as stored -
//! spendings, people, weights - and `tc-core` works out who owes whom on this side. It is
//! the same `suggest_settlement` the server would run, compiled to wasm instead of to a
//! native binary.
//!
//! That is the whole argument for the rewrite in one file: the offline client has to do
//! this itself, and so the alternative is two implementations of the same money that must
//! agree forever.

use crate::i18n::t;
use crate::dialogs::{CurrenciesDialog, PersonDialog, SpendingDialog, TourDialog, VersionsDialog};
use crate::edit::{PersonDraft, SpendingDraft};
use crate::people::PeopleTab;
use crate::push::PushBell;
use crate::queue::{self, Operation};
use crate::sync::{self, Status};
use crate::ui::{avatar_colour, initials, money, name_of};
use leptos::prelude::*;
use leptos::task::spawn_local;
use tc_core::{
    settlement_summary, split_family, suggest_settlement, Cents, Kind, Person, PersonId, Spending,
    Split, Tour, Transfer,
};

/// A screen that is waiting, has something, or has failed.
///
/// Three states, so the view has to handle all three: `match` will not compile until it
/// does, and "forgot to draw the error case" is a whole genre of bug that cannot happen.
#[derive(Clone)]
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Balance,
    People,
    Expenses,
    Stats,
    /// Only on a tour whose menu is switched on - see `crate::menu`.
    Menu,
}

/// Which dialog is open, if any.
#[derive(Clone)]
pub enum Dialog {
    Spending(SpendingDraft),
    Person(PersonDraft),
    /// The tour's own properties: name, length, archived, settling up.
    Tour(crate::edit::TourDraft),
    /// The currencies and their rates.
    Currencies,
    /// What this tour used to be, and putting one of those back.
    Versions,
    /// Whom this person pays for: those already paid for, and new ones.
    Dependants(PersonId),
}

/// How old what is on screen is, and a way to ask for newer.
///
/// How the last refresh went.
///
/// A failure carries what kind it was. "The server did not answer" and "the server answered
/// 409" are not the same news: the first is the network and waiting may fix it, the second
/// is the server saying no to this very request, and a tour that could not be saved read as
/// a tour nobody could reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    None,
    Updated,
    UpToDate,
    Failed(crate::api::Trouble),
}

/// Everything the freshness line needs, owned by the page so that it survives the redraw
/// that follows every edit.
#[derive(Clone, Copy)]
pub struct Refresh {
    /// A request to the server is in flight.
    pub busy: RwSignal<bool>,
    /// How the last one went, cleared a couple of seconds later.
    pub outcome: RwSignal<Outcome>,
    /// The last attempt failed and none has succeeded since.
    pub stale: RwSignal<bool>,
    /// Whether what is on screen came from the server rather than from this device.
    pub fresh: RwSignal<bool>,
    /// When this device's copy was stored, in milliseconds since the epoch.
    pub stored_at: RwSignal<f64>,
    /// Bumped every half minute, so "3 min ago" stops being a lie without anybody asking.
    pub tick: RwSignal<u32>,
}

/// What the reader has done to the expense list and to the ring: the search box, the sort,
/// the categories picked out, which slice is open. Owned by the page for the same reason
/// the open tab is - the screen below is rebuilt after every edit, and a filter that saving
/// an expense throws away is a filter nobody can use while editing.
#[derive(Clone, Copy)]
pub struct Sifting {
    /// The expense list's search box.
    pub search: RwSignal<String>,
    /// Sort by amount rather than by date.
    pub by_amount: RwSignal<bool>,
    /// Which way round that sort goes.
    pub newest_first: RwSignal<bool>,
    /// The categories the reader has picked out of the list, empty for all of them.
    pub chosen: RwSignal<Vec<String>>,
    /// Stats: by category rather than by person.
    pub by_category: RwSignal<bool>,
    /// Stats: what is chosen on the ring - a category, a head of several, or a person.
    pub ring: RwSignal<String>,
    /// Stats: which head we are inside, if any.
    pub drill: RwSignal<Option<String>>,
    /// Expenses: the expenses unfolded to show their details, by id. Any number of them -
    /// one at a time folded the first as soon as a second was opened to compare - and kept
    /// here so that an edit elsewhere on the page does not fold them back up.
    pub unfolded: RwSignal<Vec<String>>,
}

impl Sifting {
    fn new() -> Self {
        Self {
            search: RwSignal::new(String::new()),
            by_amount: RwSignal::new(false),
            newest_first: RwSignal::new(true),
            chosen: RwSignal::new(Vec::new()),
            by_category: RwSignal::new(true),
            ring: RwSignal::new(String::new()),
            drill: RwSignal::new(None),
            unfolded: RwSignal::new(Vec::new()),
        }
    }
}

/// What went wrong behind a status, for the line that has to say it.
fn trouble_in(status: &Status) -> crate::api::Trouble {
    match status {
        Status::Failed(f) => f.why,
        // Waiting is the network by definition, and nothing else here is a failure at all.
        _ => crate::api::Trouble::Unreachable,
    }
}

/// What says whether the server's tour has changed: its `StateGUID`, which every save moves.
///
/// The fingerprint below is the app's, and it misses any edit that keeps the counts and the
/// total - a new description, another payer, a date - so a refresh that had just brought
/// one in answered "nothing newer". It stays for a tour with no state, which only a tour
/// never saved by a server can be.
fn fingerprint(tour: &Tour) -> String {
    let state = tc_core::extras::str_of(&tour.extras, tc_core::extras::STATE);
    if state.is_empty() {
        counts_and_totals(tour)
    } else {
        state
    }
}

/// The app's own "did anything actually change" stamp, field for field.
fn counts_and_totals(tour: &Tour) -> String {
    let total: i64 = tour.spendings.iter().map(|s| s.amount.0).sum();
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        tour.name,
        tour.persons.len(),
        tour.spendings.len(),
        total,
        tc_core::extras::int_of(&tour.extras, tc_core::extras::DURATION).unwrap_or(0),
        tc_core::extras::bool_of(&tour.extras, tc_core::extras::FINALIZING),
        tc_core::extras::bool_of(&tour.extras, tc_core::extras::ARCHIVED),
        tour.current_currency.as_str(),
    )
}

/// How long ago, in words. Absolute times look identical after two refreshes a minute
/// apart, which is exactly when somebody is looking at this line.
fn ago(stored_at: f64) -> String {
    let seconds = (crate::queue::now_millis() - stored_at) / 1000.0;
    if seconds < 45.0 {
        t().sync.just_now.to_owned()
    } else if seconds < 3600.0 {
        (t().sync.min_ago)((seconds / 60.0) as i64)
    } else if seconds < 86_400.0 {
        (t().sync.h_ago)((seconds / 3600.0) as i64)
    } else {
        crate::ui::local_stamp(stored_at)
    }
}

/// What went wrong, in the words the line has room for.
///
/// The three answers are different things to do about it: wait (nobody answered), look
/// (the server refused this request and will refuse it again), or wait differently (the
/// server itself is in trouble, and the request was fine).
fn said_of(why: crate::api::Trouble) -> String {
    use crate::api::Trouble;
    match why {
        Trouble::Unreachable => t().sync.no_answer.to_owned(),
        Trouble::Ours => t().sync.unreadable.to_owned(),
        Trouble::Answered(404) => t().sync.not_on_server.to_owned(),
        Trouble::Answered(409) => t().sync.conflict.to_owned(),
        Trouble::Answered(403) => t().sync.forbidden.to_owned(),
        Trouble::Answered(code) if code >= 500 => (t().sync.server_trouble)(code),
        Trouble::Answered(code) => (t().sync.refused)(code),
    }
}

/// "from server · 3 min ago", and what to say instead when the server did not answer.
///
/// The app answers the question a reader has when the numbers look wrong - "am I looking at
/// something stale?" - and it is worth answering out loud, because both clients will happily
/// show a tour they stored days ago when there is no network.
#[component]
fn Freshness(refresh: Refresh) -> impl IntoView {
    let label = move || {
        // Reading the tick is what makes "3 min ago" become "4 min ago" on its own.
        refresh.tick.get();
        let stored = refresh.stored_at.get();
        if refresh.busy.get() {
            return (t().sync.asking.to_owned(), "");
        }
        match refresh.outcome.get() {
            Outcome::Updated => (t().sync.new_data.to_owned(), "is-ok"),
            Outcome::UpToDate => (t().sync.nothing_newer.to_owned(), "is-ok"),
            Outcome::Failed(why) => (
                (t().sync.failed)(&said_of(why)),
                "is-bad",
            ),
            Outcome::None if refresh.stale.get() => {
                ((t().sync.stale)(&ago(stored)), "is-stale")
            }
            Outcome::None => (
                format!(
                    "{} · {}",
                    if refresh.fresh.get() {
                        t().sync.from_server
                    } else {
                        t().sync.local_copy
                    },
                    ago(stored)
                ),
                "",
            ),
        }
    };

    view! {
        <span title=move || {
            let when = crate::ui::local_stamp(refresh.stored_at.get());
            if refresh.stale.get() {
                (t().sync.stale_hint)(&when)
            } else {
                when
            }
        }>
            <span class="tcn-refresh-note" class=("is-ok", move || label().1 == "is-ok")
                  class=("is-bad", move || label().1 == "is-bad")
                  class=("is-stale", move || label().1 == "is-stale")>
                {move || label().0}
            </span>
        </span>
    }
}

/// The link that signs somebody in and opens this tour.
///
/// It carries the hashed access code, which is what makes it work at all: whoever opens it
/// gets a token for that code and sees the tour without being told anything else. That also
/// means it is the whole of the security here - a link is an invitation.
#[component]
fn ShareLink(tour: Tour, tab: RwSignal<Tab>, view: RwSignal<crate::menu::View>) -> impl IntoView {
    let code = share_code(&tour);
    let said = crate::ui::Brief::new();
    // A click copies the tour's link at once, as it always has; then, for a while, one more
    // offers the open tab's - the same invitation with the tab on the end, landing the
    // newcomer on the menu rather than on wherever the tour opens.
    let offered = RwSignal::new(false);
    let offers = StoredValue::new(0u32);

    let href = StoredValue::new(format!("/goto/{}/{}", code, tour.id));
    let copy = move |with_tab: bool| {
        let href = href.get_value();
        let path = if with_tab { format!("{href}/{}", tab_address(tab.get_untracked(), view.get_untracked())) } else { href };
        copy_to_clipboard(&full_address(&path));
    };
    let share = move |_| {
        copy(false);
        said.say(t().sync.link_copied);
        // Longer than "copied" stays: long enough to decide that it was the menu you meant.
        let n = offers.get_value().wrapping_add(1);
        offers.set_value(n);
        offered.set(true);
        set_timeout(
            move || {
                if offers.try_get_value() == Some(n) {
                    offered.try_set(false);
                }
            },
            std::time::Duration::from_secs(15),
        );
    };

    view! {
        <button type="button" class="tcn-hero-link" title=t().sync.share_hint on:click=share>
            {move || if said.is_on() { said.get() } else { t().sync.share_link.to_owned() }}
        </button>
        <Show when=move || offered.get()>
            <button type="button" class="tcn-chip tcw-share-pick"
                    on:click=move |_| {
                        copy(true);
                        offered.set(false);
                        said.say(t().sync.tab_link_copied);
                    }>
                {move || (t().sync.share_tab)(tab_label(tab.get()))}
            </button>
        </Show>
    }
}

/// The hashed access code a share link carries - see [`ShareLink`].
pub(crate) fn share_code(tour: &Tour) -> String {
    tour.extras
        .0
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("AccessCodeMD5"))
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("")
        .to_owned()
}

/// An address on this site, with the site in front: what goes on the clipboard.
pub(crate) fn full_address(path: &str) -> String {
    web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .map(|o| format!("{o}{path}"))
        .unwrap_or_else(|| path.to_owned())
}

/// A tab's name, as its button says it.
fn tab_label(tab: Tab) -> &'static str {
    match tab {
        Tab::Balance => t().tour.tab_balance,
        Tab::People => t().tour.tab_people,
        Tab::Expenses => t().tour.tab_expenses,
        Tab::Stats => t().tour.tab_stats,
        Tab::Menu => t().menu.tab,
    }
}

/// Puts text on the clipboard.
///
/// Reached through `js_sys` rather than `web_sys`: the clipboard sits on `Navigator`, which
/// would mean turning on another web-sys feature for one call, and this crate is measured
/// by what it weighs.
pub(crate) fn copy_to_clipboard(text: &str) {
    use wasm_bindgen::JsCast as _;
    let Some(window) = web_sys::window() else {
        return;
    };
    let navigator = js_sys::Reflect::get(&window, &"navigator".into()).ok();
    let clipboard = navigator
        .and_then(|n| js_sys::Reflect::get(&n, &"clipboard".into()).ok())
        .filter(|c| !c.is_undefined());
    let Some(clipboard) = clipboard else { return };
    let write = js_sys::Reflect::get(&clipboard, &"writeText".into())
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if let Some(write) = write {
        let _ = write.call1(&clipboard, &text.into());
    }
}

/// Which currency the amounts are shown in.
///
/// Only the tour's own list, and only when there is more than one. Choosing is this device's
/// business: remembered here, nothing saved, nobody told (`show_in`).
#[component]
fn CurrencyPicker(tour: Tour, shown_in: RwSignal<Option<String>>) -> impl IntoView {
    // Nothing here is an edit: the choice stays on this device, and the tour is not saved.
    // See `show_in`.
    let main = crate::show_in::main_of(&tour);
    let main_name = tour
        .currencies
        .iter()
        .find(|c| c.id == main)
        .map(|c| c.name.clone())
        .unwrap_or_default();
    let showing_other = tour.current_currency != main;
    let current = if showing_other { tour.current_currency.as_str().to_owned() } else { String::new() };
    let tour_id = StoredValue::new(tour.id.as_str().to_owned());
    let pick = move |value: String| {
        let chosen = (!value.is_empty()).then_some(value);
        crate::show_in::choose(&tour_id.get_value(), chosen.as_deref());
        shown_in.set(chosen);
    };
    view! {
        // No wider than it was for the names added to the options: the closed box cuts them.
        <select class="tcn-input" style="width:auto; max-width:14em; padding:4px 8px; font-size:13px;"
                aria-label=t().tour.show_in
                on:change=move |ev| pick(event_target_value(&ev))>
            <option value="" selected=!showing_other>{(t().tour.show_in_main)(&main_name)}</option>
            {tour
                .currencies
                .iter()
                .filter(|c| c.id != main)
                .map(|c| {
                    let id = c.id.as_str().to_owned();
                    let selected = id == current;
                    // "ALL — албанский лек · Албания": what the code is, while choosing.
                    let label = match crate::rates::short_name(c.id.as_str(), &c.name) {
                        Some(what) => format!("{} — {what}", c.name),
                        None => c.name.clone(),
                    };
                    view! { <option value=id selected=selected>{label}</option> }
                })
                .collect_view()}
        </select>
        // Read in another currency: say which one the tour itself is in, and how to go back
        // to it, so that remembered choice is never taken for the tour's own figures.
        {showing_other.then(|| view! {
            // On the purple header: light text, as the rest of that row is.
            <span style="margin-left:8px; font-size:13px; color:rgba(255,255,255,.85)">
                {(t().tour.main_is)(&main_name)} " · "
                <button type="button" class="tcn-hero-link" on:click=move |_| pick(String::new())>
                    {t().tour.reset}
                </button>
            </span>
        })}
    }
}

/// Says whether anything is still waiting to reach the server.
///
/// Quiet when there is nothing to say: an app that announces "saved" after every keystroke
/// teaches people to ignore it, and then it cannot tell them the one thing that matters.
#[component]
fn SyncLine(status: RwSignal<Status>, reload: Callback<bool>, tour_id: String) -> impl IntoView {
    let tour_for_status = tour_id.clone();
    let tour_for_buttons = StoredValue::new(tour_id.clone());
    // Bumped when a queue has waited long enough to be said - see `queue::QUIET_FOR_MS`.
    let ripe = RwSignal::new(0u32);
    view! {
        // What is waiting is a fact about this device, not about the last request: it is
        // read from the queue, and the queue says when it changes. Tied to the request, the
        // line went out for as long as any load said "checking" - which is every load, and
        // one runs after every edit.
        {move || {
            queue::changes();
            // Naming the edits rather than counting them: "2 changes waiting" invites the
            // question this can answer directly. Three names and a count: with eight
            // waiting the line ran off the side of a phone, and "and 5 more" is what the
            // ninth one is worth anyway.
            let waiting: Vec<String> =
                queue::pending(&tour_id).iter().map(|op| op.describe()).collect();
            if waiting.is_empty() {
                return ().into_any();
            }
            let what = match waiting.len() {
                0..=3 => waiting.join(", "),
                n => (t().sync.and_more)(&waiting[..3].join(", "), n - 3),
            };
            // The server has said no often enough that nothing sends these by itself any
            // more: the reader decides whether to try again or let them go.
            if let Some(refused) = queue::refused(&tour_id).filter(|r| r.given_up()) {
                let count = waiting.len();
                return view! {
                    <div class="tcn-section" style="padding-bottom:0">
                        <div class="tcn-errors tcw-wraps">
                            {(t().sync.not_taken)(count, &what, &refused.why)}
                            <div class="tcw-refused-actions">
                                <button type="button" class="tcn-btn tcn-btn-sm"
                                        on:click=move |_| {
                                            queue::not_refused(&tour_for_buttons.get_value());
                                            reload.run(true);
                                        }>
                                    {t().sync.try_again}
                                </button>
                                <button type="button" class="tcn-btn tcn-btn-sm"
                                        on:click=move |_| {
                                            let sure = web_sys::window()
                                                .and_then(|w| w.confirm_with_message(
                                                    t().sync.discard_question
                                                ).ok())
                                                .unwrap_or(false);
                                            if sure {
                                                queue::discard(&tour_for_buttons.get_value());
                                                reload.run(true);
                                            }
                                        }>
                                    {t().sync.discard}
                                </button>
                            </div>
                        </div>
                    </div>
                }.into_any();
            }
            // Not for the first seconds: on a good network the edit is on the server before
            // then, and the line was a flicker after every save. Asked again when the time
            // is up; still waiting, it is said.
            ripe.track();
            let waited = queue::waiting_for(&tour_id);
            if waited < queue::QUIET_FOR_MS {
                let left = (queue::QUIET_FOR_MS - waited).max(0.0) as u64 + 50;
                set_timeout(move || { ripe.try_update(|n| *n += 1); }, std::time::Duration::from_millis(left));
                return ().into_any();
            }
            // Floating, not in the page: in the page it pushed everything below it down and
            // back up again - a tick on the shopping list made the whole list jump. Without a
            // network it stays, and floating it is in sight wherever the reader has scrolled.
            view! {
                <div class="tcw-sync-float" role="status">
                    <div class="tcn-chip tcn-chip-amber tcw-wraps">
                        {(t().sync.waiting)(&what)}
                    </div>
                </div>
            }.into_any()
        }}
        // Edits that reached the server after what they edited had been deleted there.
        // The delete stood; this says so once, until dismissed.
        {move || {
            queue::changes();
            let lost = queue::lost(&tour_for_buttons.get_value());
            if lost.is_empty() {
                return ().into_any();
            }
            let what = match lost.len() {
                1 => (t().sync.lost_one)(&lost[0]),
                _ => (t().sync.lost_many)(&lost.join(", ")),
            };
            view! {
                <div class="tcn-section" style="padding-bottom:0">
                    <div class="tcn-chip tcn-chip-amber tcw-wraps">
                        {what}
                        <button type="button" class="tcw-others-close" aria-label=t().sync.dismiss
                                on:click=move |_| queue::set_lost(&tour_for_buttons.get_value(), None)>
                            "×"
                        </button>
                    </div>
                </div>
            }.into_any()
        }}
        // Edits waiting on this device that this version of the app cannot read - see
        // `queue::pending`. Said once, until dismissed, so that they do not vanish unmentioned.
        {move || {
            queue::changes();
            let odd = queue::unreadable(&tour_for_buttons.get_value()).len();
            if odd == 0 {
                return ().into_any();
            }
            view! {
                <div class="tcn-section" style="padding-bottom:0">
                    <div class="tcn-chip tcn-chip-amber tcw-wraps">
                        {(t().sync.unreadable_edits)(odd)}
                        <button type="button" class="tcw-others-close" aria-label=t().sync.dismiss
                                on:click=move |_| queue::forget_unreadable(&tour_for_buttons.get_value())>
                            "×"
                        </button>
                    </div>
                </div>
            }.into_any()
        }}
        {move || match status.get() {
            // Nothing of this device's is waiting and the server was not reached: the copy
            // on screen is what this device had.
            Status::Waiting(0) => view! {
                <div class="tcn-section" style="padding-bottom:0">
                    <div class="tcn-chip tcn-chip-amber tcw-wraps">
                        {t().sync.offline}
                    </div>
                </div>
            }.into_any(),
            Status::Idle | Status::Synced | Status::Checking | Status::Waiting(_) => {
                ().into_any()
            }
            // Said above, with what to do about it.
            Status::Failed(_) if queue::given_up(&tour_for_status) => ().into_any(),
            Status::Failed(why) => { let why = why.to_string(); view! {
                <div class="tcn-section" style="padding-bottom:0">
                    <div class="tcn-errors">
                        {why}
                        <button type="button" class="tcn-btn tcn-btn-sm" style="margin-left:10px"
                                on:click=move |_| reload.run(true)>
                            {t().sync.try_again}
                        </button>
                    </div>
                </div>
            }.into_any() }
        }}
    }
}
/// What a delete button asks for.
#[derive(Clone)]
pub enum Removal {
    Spending(Spending),
    Person(Person),
}

#[component]
pub fn TourPage(id: String, landing: crate::Landing) -> impl IntoView {
    let (state, set_state) = signal(Load::Loading);
    let status = RwSignal::new(Status::Idle);
    // Which tab is open lives here, above the screen that is rebuilt whenever the tour is
    // reloaded - which happens after every edit. Kept inside, it meant that saving an
    // expense answered by throwing the reader back to Balance.
    // An address that names a tab wins; otherwise the tab this tour was last on, and only
    // then the one it opens on.
    let asked_for = !matches!(landing, crate::Landing::Unsaid);
    let left_on = (!asked_for).then(|| tab_left_on(&id)).flatten();
    let tab = RwSignal::new(left_on.unwrap_or_else(|| tab_of(landing)));
    // Which currency this device reads the tour in; above the screen, like the tab.
    let shown_in = RwSignal::new(crate::show_in::chosen(&id));
    // Whether that was an answer or a placeholder. The app settles this once and leaves it:
    // a reader who has moved to another tab does not want the next refresh moving them back.
    let tab_settled = RwSignal::new(asked_for || left_on.is_some());
    {
        let id = id.clone();
        Effect::new(move |_| leaving_tab(&id, tab.get()));
    }
    // The address bar says which tab is open, so that it can be copied and sent: "the menu"
    // is a link, not "open the tour and tap Menu". Replaced, not pushed - switching tabs is
    // not somewhere Back should step through.
    // And for the Menu tab: plan or shopping, and whose shopping - the view an address
    // names, if it names one.
    let menu_state = crate::menu::MenuState::new(&id);
    // The tour card's fold, chosen by its button (see `TourView`): here, above every redraw.
    let card_fold: RwSignal<Option<bool>> = RwSignal::new(None);
    if let crate::Landing::Menu(Some(view)) = landing {
        menu_state.view.set(view);
    }
    // A shopping link names whose shopping, and whether the others' lines show: taken once,
    // here, and then the address goes on without it - a reload later must not undo a
    // choice made since.
    if let Some(w) = web_sys::window() {
        let asked = w.location().search().unwrap_or_default();
        if menu_state.take_link(&id, &asked) {
            if let Ok(path) = w.location().pathname() {
                let _ = w.history().map(|h| h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&path)));
            }
        }
    }
    {
        let id = id.clone();
        Effect::new(move |_| {
            let address = address_of(&id, tab.get(), menu_state.view.get());
            if let Some(w) = web_sys::window() {
                if w.location().pathname().ok().as_deref() != Some(address.as_str()) {
                    let _ = w.history().map(|h| {
                        h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&address))
                    });
                }
            }
        });
    }
    let mode = use_context::<RwSignal<crate::mode::UiMode>>();
    let settle_tab = move |tour: &Tour| {
        if !tab_settled.get_untracked() {
            tab.set(opens_on(tour));
            tab_settled.set(true);
        }
        // Asked for the menu - by an address, or by being left on it - where there is none:
        // switched off since, or the compact view, which has no Menu tab. The tour's own tab,
        // not a blank page.
        let compact = mode.is_some_and(|m| m.get_untracked() == crate::mode::UiMode::Mini);
        if tab.get_untracked() == Tab::Menu
            && (compact || tc_core::menu::Menu::shown(&queue::with_pending(tour)).is_none())
        {
            // A template opens on its menu; with none to show, on its people.
            tab.set(match opens_on(tour) {
                Tab::Menu => Tab::People,
                other => other,
            });
        }
    };

    // What the reader has filtered the list down to, owned here for the same reason.
    let sifting = Sifting::new();
    // And the same for the People tab: whose card is open, what is in its search box.
    let people_state = crate::people::People::new();

    let refresh = Refresh {
        busy: RwSignal::new(false),
        outcome: RwSignal::new(Outcome::None),
        stale: RwSignal::new(false),
        fresh: RwSignal::new(false),
        stored_at: RwSignal::new(queue::cached_at(&id).unwrap_or_else(queue::now_millis)),
        tick: RwSignal::new(0),
    };
    // The wording of "3 min ago" has to keep up with the clock, and nothing else on this
    // page changes to make it. Half a minute is the app's interval.
    //
    // Taken down with the page. Without `on_cleanup` every tour ever opened left a timer
    // behind, waking the tab to bump a signal of a screen that is gone - four tours, four
    // timers, still ticking on the tour list.
    let tick = refresh.tick;
    if let Ok(clock) = leptos::prelude::set_interval_with_handle(
        move || {
            tick.try_update(|t| *t = t.wrapping_add(1));
        },
        std::time::Duration::from_secs(30),
    ) {
        on_cleanup(move || clock.clear());
    }

    // A tour opened on this device before is drawn from what we have, at once, and the
    // server is asked in the background - the way the app itself does it. Waiting for the
    // answer first is a blank screen for as long as the network takes, to show numbers that
    // are almost always the ones already in hand. What arrives replaces it, and the line
    // under the title says which of the two is on screen.
    // The name in the top bar, set as soon as there is one to set - from the local copy
    // before the server has answered, which is the whole point of having kept it.
    let where_we_are = use_context::<crate::place::Current>();
    let show_name = move |tour: &Tour| {
        if let Some(place) = where_we_are {
            crate::place::name_is(place, tour.id.as_str(), &tour.name);
        }
    };

    // Leaving the tour closes whatever was open on it.
    if let Some(editing) = use_context::<crate::Editing>() {
        on_cleanup(move || {
            editing.0.try_set(false);
        });
    }

    // Who else is changing this tour: asked while the page is open, see `others`. Owned
    // here, above the view that every load rebuilds, and handed down as context.
    let others = crate::others::Others::new();
    provide_context(others);

    if let Some(known) = queue::cached(&id) {
        others.showing(&known);
        show_name(&known);
        settle_tab(&known);
        set_state.set(Load::Ready(queue::with_pending(&known)));
        status.set(Status::Checking);
    }

    // Arriving is the same operation as saving: drain whatever is queued, then show what
    // the server has with anything still waiting applied on top. So a reload after an
    // offline edit finishes the job by itself.
    // `true` means a reader pressed refresh. Arriving on the tour and saving an edit reload
    // it too, and neither of those should announce itself: the spinner and the green "✓
    // server has nothing newer" are an answer to a question, and nobody asked one. The app
    // draws the same line and sets that state only from its refresh button.
    let load = Callback::new({
        let id = id.clone();
        move |asked: bool| {
            if refresh.busy.get_untracked() {
                others.missed();
                return;
            }
            // A fetch `others` asked for only fetches: it must never become a second send of
            // a queue that a save is already sending.
            let quiet = others.fetch_only();
            others.loading.set(true);
            let id = id.clone();
            if asked {
                refresh.busy.set(true);
            }
            refresh.outcome.set(Outcome::None);
            // What is on screen now, to tell "nothing has changed" from "here is the change".
            let before = match state.get_untracked() {
                Load::Ready(t) => fingerprint(&t),
                _ => String::new(),
            };
            let started = queue::now_millis();
            if matches!(state.get_untracked(), Load::Ready(_)) {
                status.set(Status::Checking);
            }
            spawn_local(async move {
                let (tour, st) = if quiet {
                    sync::fetch(&id).await
                } else {
                    sync::push(&id).await
                };
                let answered = matches!(st, Status::Idle | Status::Synced);
                // What went wrong, kept before the status is handed over to the screen.
                let why = trouble_in(&st);
                status.set(st);

                if let Some(t) = &tour {
                    if answered {
                        refresh.fresh.set(true);
                        refresh.stored_at.set(queue::now_millis());
                    }
                    if asked {
                        refresh.outcome.set(if !answered {
                            Outcome::Failed(why)
                        } else if fingerprint(t) == before {
                            Outcome::UpToDate
                        } else {
                            Outcome::Updated
                        });
                    }
                    // The warning is not a verdict on one press: it says the copy on screen
                    // is this device's, and it goes as soon as anything arrives from the
                    // server, whoever asked for it.
                    refresh.stale.set(!answered);
                } else {
                    if asked {
                        refresh.outcome.set(Outcome::Failed(why));
                    }
                    refresh.stale.set(true);
                }

                if let Some(t) = &tour {
                    show_name(t);
                    settle_tab(t);
                }
                if let Some(t) = &tour {
                    others.showing(t);
                }
                match &tour {
                    Some(t) if answered => others.landed(t),
                    _ => others.missed(),
                }
                others.loading.try_set(false);
                set_state.set(match tour {
                    Some(t) => Load::Ready(queue::with_pending(&t)),
                    None => Load::Failed(t().sync.never_opened.into()),
                });

                // A local server answers in milliseconds; hold the spinner long enough to
                // be seen, or a refresh looks like a button that does nothing.
                let elapsed = queue::now_millis() - started;
                let hold = if asked {
                    (450.0 - elapsed).max(0.0) as u64
                } else {
                    0
                };
                leptos::prelude::set_timeout(
                    move || refresh.busy.set(false),
                    std::time::Duration::from_millis(hold),
                );

                // Then the verdict fades and the line goes back to saying where the copy
                // came from. A failure deserves a longer look than a success.
                let mine = refresh.outcome.get_untracked();
                let shown = if matches!(mine, Outcome::Failed(_)) { 5000 } else { 2200 };
                leptos::prelude::set_timeout(
                    move || {
                        if refresh.outcome.get_untracked() == mine {
                            refresh.outcome.set(Outcome::None);
                        }
                    },
                    std::time::Duration::from_millis(shown + hold),
                );
            });
        }
    });
    load.run(false);
    others.watch(id.clone(), load, status);

    view! {
        <crate::others::OthersLine others=others />
        // Out of the browser's scroll anchoring. Every save draws the tour again, and while
        // the new drawing and the old were both in the page the browser kept the row under
        // the pointer in place by scrolling down by the new one's height - and when the old
        // one went, there was nothing left below: a tick on the shopping list landed the
        // reader at the end of the page. Nothing here needs anchoring; the page keeps its own
        // place (`keep_scroll`).
        <div style="overflow-anchor:none">
        {move || match state.get() {
            Load::Loading => view! { <div class="tcn-loading">{t().sync.loading}</div> }.into_any(),
            Load::Failed(why) => view! {
                <div class="tcn-section">
                    <div class="tcn-errors">{why}</div>
                    <a class="tcn-btn" href="/">{t().sync.go_to_tours}</a>
                </div>
            }.into_any(),
            Load::Ready(tour) => {
                // In the currency this reader chose to read it in, if any - see `show_in`.
                let tour = crate::show_in::view_of(&tour, shown_in.get().as_deref());
                request_animation_frame(back_where_it_was);
                view! {
                    <TourView tour=tour reload=load status=status landing=landing tab=tab
                              refresh=refresh sifting=sifting people=people_state
                              menu=menu_state shown_in=shown_in card_fold=card_fold />
                }.into_any()
            }
        }}
        </div>
    }
}

thread_local! {
    /// Where the page was scrolled to when an edit was made, and until when to hold it there.
    static KEEP_SCROLL: std::cell::Cell<Option<(f64, f64)>> = const { std::cell::Cell::new(None) };
}

/// How long after an edit its redraws keep the reader's place: the one from this device's
/// copy and the one from the server's answer.
const KEEP_FOR_MS: f64 = 2500.0;

/// Remembers where the page is, for the redraws an edit is about to cause.
fn keep_scroll() {
    if let Some(w) = web_sys::window() {
        let y = w.scroll_y().unwrap_or(0.0);
        KEEP_SCROLL.with(|k| k.set(Some((y, js_sys::Date::now() + KEEP_FOR_MS))));
    }
}

/// After a redraw: back to where the page was when the edit was made, if that was a moment
/// ago and the page has moved.
fn back_where_it_was() {
    let Some((y, until)) = KEEP_SCROLL.with(|k| k.get()) else { return };
    if js_sys::Date::now() > until {
        KEEP_SCROLL.with(|k| k.set(None));
        return;
    }
    if let Some(w) = web_sys::window() {
        if (w.scroll_y().unwrap_or(y) - y).abs() > 1.0 {
            w.scroll_to_with_x_and_y(0.0, y);
        }
    }
}

#[component]
fn TourView(
    tour: Tour,
    reload: Callback<bool>,
    status: RwSignal<Status>,
    /// Which tab the address asked for, and whether it asked for the expense dialog too.
    landing: crate::Landing,
    /// Which tab is open. Owned by the page above, so that it survives a redraw.
    tab: RwSignal<Tab>,
    /// The state of the last refresh, likewise owned above.
    refresh: Refresh,
    /// What the list and the ring are filtered to, likewise owned above.
    sifting: Sifting,
    /// What is open and typed on the People tab, likewise owned above.
    people: crate::people::People,
    /// Plan or shopping on the Menu tab, and whose shopping - likewise owned above.
    menu: crate::menu::MenuState,
    /// Which currency this device reads the tour in, if not its main one.
    shown_in: RwSignal<Option<String>>,
    /// The card folded or unfolded by its button, `None` until then - likewise owned above:
    /// every edit redraws this view, and a tick on the shopping must not unfold it.
    card_fold: RwSignal<Option<bool>>,
) -> impl IntoView {
    // Every figure on this screen is in this tour's currency: with cents or without.
    crate::ui::show_cents_for(&tour);
    // Every avatar on this screen can now tell one Дима from another.
    provide_context(crate::ui::Peers(
        tour.persons.iter().map(|p| p.name.clone()).collect(),
    ));

    let dialog: RwSignal<Option<Dialog>> = RwSignal::new(None);
    let tour_id = tour.id.as_str().to_owned();

    // The page above has to know when a form is open, to keep somebody else's change from
    // replacing the tour under it.
    let others = use_context::<crate::others::Others>();
    // The page above needs it to keep somebody else's change from replacing the tour under
    // an open form; the app above that needs it for a tapped notification, which would
    // otherwise walk out of the form and take what is typed in it with it.
    let editing = use_context::<crate::Editing>();
    Effect::new(move |_| {
        let open = dialog.with(|d| d.is_some());
        if let Some(o) = others {
            o.editing.set(open);
        }
        if let Some(e) = editing {
            e.0.set(open);
        }
    });

    // A link straight to "record an expense" opens with the dialog already up: that is what
    // the app's own /tour/x/spending/add does, and it is how the button on a phone's home
    // screen gets somebody to a keypad in one tap.
    if landing == crate::Landing::AddSpending {
        dialog.set(Some(Dialog::Spending(SpendingDraft::new(&tour))));
    }

    // Every edit takes the same road: write it down, try to send it, redraw from whatever
    // came back. Nothing here waits for the network to decide what to show.
    let apply = {
        let tour_id = tour_id.clone();
        Callback::new(move |op: Operation| {
            let tour_id = tour_id.clone();
            // Counted before the form closes: closing it is what makes `others` look again,
            // and this save moves the state as surely as anybody else's would.
            if let Some(o) = others {
                o.saving.update(|n| *n += 1);
            }
            keep_scroll();
            dialog.set(None);
            spawn_local(async move {
                let (_, st) = sync::record(&tour_id, op).await;
                if let Some(o) = others {
                    o.saving.try_update(|n| *n = n.saturating_sub(1));
                }
                status.set(st);
                reload.run(false);
            });
        })
    };

    // Computed from a borrowed tour. No copy of it is made to calculate over - which is the
    // point `tc-core::calc` is written to make.
    let transfers = suggest_settlement(&tour).unwrap_or_default();
    let (family, between): (Vec<Transfer>, Vec<Transfer>) = {
        let (f, b) = split_family(&transfers);
        // Dividing in whole cents leaves dust, and the settlement dutifully proposes moving
        // it: on one of the tours here, six separate payments of two cents. The app does not
        // show them and neither does this - below the threshold is not money anybody is
        // going to hand over. They are only dropped from the *display*: the People tab is
        // given the settlement entire, because "has this person anything at all to pay"
        // is a question about the dust too.
        let worth_showing =
            |t: &&Transfer| tour.convert(t.amount, &t.currency).abs() > crate::settings::threshold(&tour);
        (
            f.into_iter().filter(worth_showing).cloned().collect(),
            b.into_iter().filter(worth_showing).cloned().collect(),
        )
    };

    let unit = crate::ui::unit(&tour);

    // What the app counts as spending - a payback is not an expense - worked out by the
    // same function the list's figure comes from, so the two cannot drift apart.
    let total_spent: Cents = tc_core::spent_on_expenses(&tour);

    let real: Vec<Spending> = tour
        .spendings
        .iter()
        .filter(|s| s.kind.counts(false))
        .cloned()
        .collect();

    let left_to_settle: Cents = between
        .iter()
        .map(|t| tour.convert(t.amount, &t.currency))
        .sum();

    let how_many_people = tour.persons.len();
    let expenses = real.len();
    let title = tour.name.clone();

    // Deleting is the one edit with no dialog, so it does its own asking.
    let tour_for_delete = StoredValue::new(tour.clone());
    let delete = Callback::new(move |what: Removal| {
        let question = match &what {
            Removal::Spending(s) => (t().tour.delete_expense)(&s.description),
            Removal::Person(p) => {
                // Somebody an expense still holds is not removed - see tc_core::removal -
                // and the reader is told which expenses, rather than asked a question whose
                // answer would be refused.
                let tour = tour_for_delete.get_value();
                let holds = tc_core::removal::what_holds(&tour, &p.id);
                if !holds.is_empty() {
                    if let Some(w) = web_sys::window() {
                        let _ = w.alert_with_message(&(t().tour.cannot_remove)(&p.name, &holds.paid, &holds.only_for));
                    }
                    return;
                }
                // What goes with them, in the order somebody would notice it: the money
                // first, then the family.
                let mut also = Vec::new();
                match tc_core::removal::shared_in(&tour, &p.id) {
                    0 => {}
                    n => also.push((t().tour.shares_go)(n)),
                }
                match tc_core::removal::children_of(&tour, &p.id) {
                    0 => {}
                    n => also.push((t().tour.leave_family)(n)),
                }
                match also.len() {
                    0 => (t().tour.delete_person)(&p.name),
                    _ => (t().tour.delete_person_then)(&p.name, &also),
                }
            }
        };
        let confirmed = web_sys::window()
            .and_then(|w| w.confirm_with_message(&question).ok())
            .unwrap_or(false);
        if !confirmed {
            return;
        }
        apply.run(match &what {
            Removal::Spending(s) => Operation::RemoveSpending(s.id.clone()),
            Removal::Person(p) => Operation::RemovePerson(p.id.clone()),
        });
    });

    let close = Callback::new(move |_: ()| dialog.set(None));

    // Each `Show` body is its own closure, and a `String` is not `Copy`: one clone per
    // place that needs it, made here where it is obvious, rather than a borrow that would
    // have to outlive them all. This is the tax the compiler charges for knowing that no
    // two of these can be reading a value somebody else is changing.
    let unit_metrics = unit.clone();
    let unit_balance = unit.clone();
    let unit_expenses = unit.clone();
    let tour_for_share = tour.clone();
    let tour_for_rename = tour.clone();
    let tour_for_currency = tour.clone();
    let unit_stats = unit.clone();
    let real_for_stats = real.clone();
    let tour_for_stats = tour.clone();
    let tour_for_menu = tour.clone();
    let has_menu = tc_core::menu::Menu::shown(&tour).is_some();
    let tour_for_balance = tour.clone();
    let tour_for_people = tour.clone();
    let unit_people = unit.clone();
    // The People tab wants every payment, family ones included: what somebody hands over
    // covers the people they pay for, and that is a different figure from their own debt.
    let all_transfers = transfers.clone();
    let all_for_balance = transfers.clone();
    let tour_for_expenses = tour.clone();
    let tour_for_fab = tour.clone();
    let tour_for_dialog = tour.clone();
    let tour_for_versions = tour.clone();
    let tour_for_explain = tour.clone();
    let tour_for_explain2 = tour.clone();
    let tour_for_explain3 = tour.clone();
    let tour_for_explain4 = tour.clone();
    let tour_for_currencies = tour.clone();
    let tour_id_for_bell = tour_id.clone();
    let fin = tc_core::extras::bool_of(&tour.extras, tc_core::extras::FINALIZING);
    let arch = tc_core::extras::bool_of(&tour.extras, tc_core::extras::ARCHIVED);

    // One explanation open at a time, wherever it was asked for.
    let explaining: crate::explain::Open = RwSignal::new(None);
    provide_context(explaining);

    let mode = use_context::<RwSignal<crate::mode::UiMode>>()
        .unwrap_or_else(|| RwSignal::new(crate::mode::UiMode::Full));

    // The small interface is the same tour drawn as rows. Everything above it - the sync,
    // the queue, the dialogs - is shared, so this is a choice of surface and not of app.
    let mini_tour = tour.clone();
    let mini_dialog_tour = tour.clone();

    // Read once, not tracked: the page is rebuilt when the switch moves (see `main`), which
    // is what a change of interface should do anyway - every open dialog and every folded
    // row belongs to the surface being left.
    if mode.get_untracked() == crate::mode::UiMode::Mini {
        return view! {
            <crate::mini::MiniTour tour=mini_tour reload=reload status=status tab=tab
                                   apply=apply dialog=dialog delete=delete
                                   picked=sifting.chosen menu=menu />
            <crate::mini::MiniDialogs tour=mini_dialog_tour dialog=dialog
                                      close=close apply=apply />
        }
        .into_any();
    }

    // On a phone the card is a third of the screen. Folded to its name line it lets the
    // shopping list start on the first screen: so by itself on the shopping, and wherever it
    // is asked. Wider screens have room - there the fold does nothing and has no button (CSS).
    let folded = move || {
        card_fold
            .get()
            .unwrap_or_else(|| tab.get() == Tab::Menu && menu.view.get() == crate::menu::View::Shopping)
    };

    view! {
        <div class="tcn-hero" class:is-folded=folded>
            // Name, edit and reload on one line, as in the app: the two things you do *to*
            // the tour rather than inside it, next to what they act on.
            <div class="tcn-hero-top">
                <div class="tcn-hero-name">{title.clone()}</div>
                <button type="button" class="tcn-iconbtn" title=t().tour.edit_tour
                        aria-label=t().tour.edit_tour
                        on:click={
                            let t = tour_for_rename.clone();
                            move |_| dialog.set(Some(Dialog::Tour(crate::edit::TourDraft::for_dialog(&t))))
                        }>
                    <crate::icon::Icon name="edit" />
                </button>
                <button type="button" class="tcn-iconbtn" title=t().tour.reload
                        aria-label=t().tour.reload
                        prop:disabled=move || refresh.busy.get()
                        on:click=move |_| reload.run(true)>
                    <span class:tcn-spin=move || refresh.busy.get()>
                        <crate::icon::Icon name="refresh" />
                    </span>
                </button>
                <button type="button" class="tcn-iconbtn tcw-hero-fold"
                        title=move || if folded() { t().tour.card_unfold } else { t().tour.card_fold }
                        aria-label=move || if folded() { t().tour.card_unfold } else { t().tour.card_fold }
                        aria-expanded=move || (!folded()).to_string()
                        on:click=move |_| card_fold.set(Some(!folded()))>
                    {move || if folded() { "▾" } else { "▴" }}
                </button>
            </div>

            {(fin || arch).then(|| view! {
                <div class="tcn-hero-badges">
                    {fin.then(|| view! {
                        <span class="tcn-chip tcn-chip-amber"
                              title=t().tour.settling_hint>{t().tour.settling}</span>
                    })}
                    {arch.then(|| view! {
                        <span class="tcn-chip"
                              title=t().tour.archived_hint>
                            {t().tour.archived}
                        </span>
                    })}
                </div>
            })}

            // The same row, in the same order, as the app's: how fresh this is, then the
            // three things you can do with the tour as a whole, then the bell.
            <div class="tcn-hero-sub">
                // No dots between these: when the row wraps they are left hanging at a line's end.
                <Freshness refresh=refresh />
                <button type="button" class="tcn-hero-chip"
                        title=t().tour.currencies_hint
                        on:click=move |_| dialog.set(Some(Dialog::Currencies))>
                    <crate::icon::Icon name="settings" />
                    {t().tour.currencies}
                </button>
                <ShareLink tour=tour_for_share.clone() tab=tab view=menu.view />
                <span class="tcn-legacy-btn">
                    <button type="button" class="tcn-hero-link"
                            on:click=move |_| dialog.set(Some(Dialog::Versions))>
                        {t().tour.versions}
                    </button>
                </span>
                <PushBell tour_id=tour_id_for_bell.clone() />
            </div>

            {(tour_for_currency.currencies.len() > 1).then(|| view! {
                <div class="tcn-hero-sub" style="margin-top:8px">
                    <span title=t().tour.show_in_hint>
                        {t().tour.show_in}
                    </span>
                    <CurrencyPicker tour=tour_for_currency.clone() shown_in=shown_in />
                </div>
            })}

            <div class="tcn-hero-metrics">
                <Metric label=t().tour.total_spent value=money(total_spent) unit=unit_metrics.clone()
                        what={
                            let t = tour_for_explain.clone();
                            Callback::new(move |()| crate::explain::total_spent(&t))
                        } />
                <Metric label=t().tour.people value=how_many_people.to_string() unit=String::new()
                        what={
                            let t = tour_for_explain2.clone();
                            Callback::new(move |()| crate::explain::people(&t))
                        } />
                <Metric label=t().tour.expenses value=expenses.to_string() unit=String::new()
                        what={
                            let t = tour_for_explain3.clone();
                            Callback::new(move |()| crate::explain::expenses(&t))
                        } />
                <Metric label=t().tour.left_to_settle value=money(left_to_settle) unit=unit_metrics.clone()
                        what={
                            let t = tour_for_explain4.clone();
                            let between = between.clone();
                            Callback::new(move |()| crate::explain::left_to_settle(&t, &between))
                        } />
            </div>
        </div>

        <crate::explain::ExplainSheet open=explaining />

        <SyncLine status=status reload=reload tour_id=tour_id.clone() />

        <nav class="tcn-tabs" role="tablist" aria-label=t().tour.sections>
            <TabButton tab=tab mine=Tab::Balance label=t().tour.tab_balance count=Some(between.len()) />
            <TabButton tab=tab mine=Tab::People label=t().tour.tab_people count=Some(how_many_people) />
            <TabButton tab=tab mine=Tab::Expenses label=t().tour.tab_expenses count=Some(expenses) />
            <TabButton tab=tab mine=Tab::Stats label=t().tour.tab_stats count=None />
            {has_menu.then(|| view! {
                <TabButton tab=tab mine=Tab::Menu label=t().menu.tab count=None />
            })}
        </nav>

        <Show when=move || tab.get() == Tab::Balance>
            <BalanceTab tour=tour_for_balance.clone() apply=apply
                        all_for_summary=all_for_balance.clone() between=between.clone()
                        family=family.clone() unit=unit_balance.clone() />
        </Show>

        <Show when=move || tab.get() == Tab::People>
            <PeopleTab tour=tour_for_people.clone() people=people
                       transfers=all_transfers.clone()
                       unit=unit_people.clone() dialog=dialog delete=delete />
        </Show>

        <Show when=move || tab.get() == Tab::Expenses>
            <ExpensesTab tour=tour_for_expenses.clone() spendings=real.clone()
                         unit=unit_expenses.clone() dialog=dialog delete=delete
                         sifting=sifting />
        </Show>

        <Show when=move || tab.get() == Tab::Stats>
            <StatsTab tour=tour_for_stats.clone() spendings=real_for_stats.clone()
                      unit=unit_stats.clone() sifting=sifting tab=tab />
        </Show>

        <Show when=move || has_menu && tab.get() == Tab::Menu>
            <crate::menu::MenuTab tour=tour_for_menu.clone() state=menu apply=apply dialog=dialog />
        </Show>

        <crate::ui::ToTop />

        <button type="button" class="tcn-btn tcn-btn-primary tcn-fab"
                on:click={
                    let tour = tour_for_fab.clone();
                    move |_| dialog.set(Some(Dialog::Spending(SpendingDraft::new(&tour))))
                }>
            {t().tour.spend}
        </button>

        {move || {
            let tour = tour_for_dialog.clone();
            dialog.get().map(|d| match d {
                Dialog::Spending(draft) => {
                    // A blank new expense opens where the last one was left off.
                    let (draft, carried) = crate::drafts::carry_spending(&tour, draft);
                    view! {
                        <SpendingDialog tour=tour draft=draft carried_over=carried
                                        on_close=close on_apply=apply />
                    }.into_any()
                }
                Dialog::Person(draft) => {
                    let (draft, carried) = crate::drafts::carry_person(&tour, draft);
                    view! {
                        <PersonDialog tour=tour draft=draft carried_over=carried
                                      on_close=close on_apply=apply />
                    }.into_any()
                }
                Dialog::Tour(draft) => view! {
                    <TourDialog draft=draft on_close=close on_apply=apply />
                }.into_any(),
                Dialog::Currencies => view! {
                    <CurrenciesDialog tour=tour_for_currencies.clone() on_close=close on_apply=apply />
                }.into_any(),
                Dialog::Versions => view! {
                    <VersionsDialog tour=tour_for_versions.clone() on_close=close />
                }.into_any(),
                Dialog::Dependants(payer) => view! {
                    <crate::dialogs::DependantsDialog tour=tour payer=payer on_close=close on_apply=apply />
                }.into_any(),
            })
        }}
    }
    .into_any()
}

#[component]
fn ExpensesTab(
    tour: Tour,
    spendings: Vec<Spending>,
    unit: String,
    dialog: RwSignal<Option<Dialog>>,
    delete: Callback<Removal>,
    sifting: Sifting,
) -> impl IntoView {
    let Sifting { search, by_amount, newest_first, chosen, unfolded, .. } = sifting;

    let categories = categories_in_order(&spendings);

    let name_of_id = {
        let tour = tour.clone();
        move |id: &PersonId| name_of(tour.person(id))
    };

    view! {
        <div class="tcn-section">
            <div class="tcn-toolbar">
                <div class="tcn-search">
                    <span class="tcn-search-icon">"🔎"</span>
                    <input type="text" placeholder=t().expenses.search
                           prop:value=move || search.get()
                           on:input=move |ev| search.set(event_target_value(&ev)) />
                    <Show when=move || !search.get().is_empty()>
                        <button type="button" class="tcn-search-clear" title=t().expenses.clear
                                on:click=move |_| search.set(String::new())>"✕"</button>
                    </Show>
                </div>
                <button type="button" class="tcn-btn tcn-btn-sm"
                        class:tcn-btn-primary=move || !by_amount.get()
                        on:click=move |_| {
                            if by_amount.get() { by_amount.set(false) } else { newest_first.update(|d| *d = !*d) }
                        }>
                    {t().expenses.date} {move || if by_amount.get() { "" } else if newest_first.get() { "↓" } else { "↑" }}
                </button>
                <button type="button" class="tcn-btn tcn-btn-sm"
                        class:tcn-btn-primary=move || by_amount.get()
                        on:click=move |_| {
                            if by_amount.get() { newest_first.update(|d| *d = !*d) } else { by_amount.set(true) }
                        }>
                    {t().expenses.amount} {move || if by_amount.get() { if newest_first.get() { "↓" } else { "↑" } } else { "" }}
                </button>
            </div>

            {(!categories.is_empty()).then(|| view! {
                <div class="tcn-chips" style="margin-bottom: 10px;">
                    {categories
                        .iter()
                        .map(|c| {
                            let c = c.clone();
                            let mine = c.clone();
                            view! {
                                <span class="tcn-chip tcn-filter-chip"
                                      class:is-on=move || chosen.get().contains(&mine)
                                      on:click={
                                          let c = c.clone();
                                          move |_| chosen.update(|list| {
                                              if let Some(i) = list.iter().position(|x| x == &c) {
                                                  list.remove(i);
                                              } else {
                                                  list.push(c.clone());
                                              }
                                          })
                                      }>
                                    {c.clone()}
                                </span>
                            }
                        })
                        .collect_view()}
                    <Show when=move || !chosen.get().is_empty()>
                        <span class="tcn-chip tcn-filter-chip"
                              on:click=move |_| chosen.set(Vec::new())>{t().expenses.clear_filter}</span>
                    </Show>
                </div>
            })}

            {move || {
                let needle = search.get().trim().to_lowercase();
                let cats = chosen.get();
                let all_count = spendings.len();
                let mut shown: Vec<Spending> = spendings
                    .iter()
                    .filter(|s| cats.is_empty() || cats.iter().any(|c| c == s.category.trim()))
                    .filter(|s| {
                        needle.is_empty()
                            || s.description.to_lowercase().contains(&needle)
                            || s.category.to_lowercase().contains(&needle)
                            || name_of_id(&s.from).to_lowercase().contains(&needle)
                    })
                    .cloned()
                    .collect();

                order_rows(&mut shown, by_amount.get(), newest_first.get(), &tour);

                // What the header counts and what this list counts have to agree, and the
                // difference is worth naming rather than hiding: a payback has no category
                // and is not spending, however much money moved.
                let counted: Cents = shown
                    .iter()
                    .filter(|s| !s.category.trim().is_empty())
                    .map(|s| tour.amount_in_current(s))
                    .sum();
                let uncounted: Cents = shown
                    .iter()
                    .filter(|s| s.category.trim().is_empty())
                    .map(|s| tour.amount_in_current(s))
                    .sum();

                if shown.is_empty() {
                    return view! {
                        <div class="tcn-empty">
                            <span class="tcn-empty-icon">"🔍"</span>
                            <div class="tcn-empty-title">{t().expenses.nothing_matches}</div>
                        </div>
                    }.into_any();
                }

                // Grouped by day when in date order; a list sorted by amount has no days.
                let mut groups: Vec<(String, Vec<Spending>)> = Vec::new();
                if by_amount.get() {
                    groups.push((String::new(), shown.clone()));
                } else {
                    for s in &shown {
                        let day = s.day().unwrap_or("").to_owned();
                        match groups.last_mut() {
                            Some((d, list)) if *d == day => list.push(s.clone()),
                            _ => groups.push((day, vec![s.clone()])),
                        }
                    }
                }

                let unit_here = unit.clone();
                let unit_days = unit.clone();
                let tour_here = tour.clone();
                let tour_for_sums = tour.clone();
                let tour_for_uncounted = tour.clone();
                let tour_for_days = tour.clone();
                let shown_for_sums: Vec<Spending> = shown.iter().map(|s| (*s).clone()).collect();
                let shown_for_uncounted = shown_for_sums.clone();
                let shown_for_uncounted_label = shown_for_sums.clone();
                let open_from = StoredValue::new((tour.clone(), shown_for_sums.clone(), unit.clone()));
                view! {
                    <div class="tcn-summary">
                        <span><b>{(t().expenses.count)(shown.len())}</b></span>
                        <span>
                            {t().expenses.spent}
                            <crate::explain::Explain what={
                                let tour = tour_for_sums.clone();
                                let rows = shown_for_sums.clone();
                                Callback::new(move |()| crate::explain::shown_total(&tour, &rows))
                            }>
                                <b>{money(counted)}</b>" " {unit_here.clone()}
                            </crate::explain::Explain>
                        </span>
                        {(!uncounted.is_zero()).then(|| view! {
                            <span class="tcn-hint">
                                "+ "
                                <crate::explain::Explain what={
                                    let tour = tour_for_uncounted.clone();
                                    let rows = shown_for_uncounted.clone();
                                    Callback::new(move |()| crate::explain::uncounted(&tour, &rows))
                                }>
                                    {money(uncounted)} " " {uncounted_label(&shown_for_uncounted_label)}
                                </crate::explain::Explain>
                            </span>
                        })}
                        // Which days this list covers, and whether it is all of them.
                        {span_of(&shown_for_sums).map(|(first, last)| view! {
                            <span>{t().expenses.from_to[0]} <b>{first}</b> {t().expenses.from_to[1]} <b>{last}</b></span>
                        })}
                        {(shown.len() != all_count).then(|| view! {
                            <span style="color: var(--tcn-primary)">
                                {t().expenses.filtered_out_of} {all_count}
                            </span>
                        })}
                        // Only folding: unfolding every expense of a long trip at once is a
                        // wall nobody reads. The ones open, added up: open the taxi and the
                        // two dinners, and here is what they came to - the list's own total
                        // counts whatever the search and categories left.
                        <Show when=move || unfolded.with(|u| !u.is_empty())>
                            <span class="tcn-hint tcw-open-sum">{move || {
                                // Counted as the line beside it counts: spending is what has a
                                // category; a payback is said apart, not added to the taxi.
                                let (open, counted, uncounted) = unfolded.with(|u| open_from.with_value(|(tour, shown, _)| {
                                    let open: Vec<Spending> = shown
                                        .iter()
                                        .filter(|s| u.iter().any(|id| id == s.id.as_str()))
                                        .cloned()
                                        .collect();
                                    let sum = |spent: bool| open
                                        .iter()
                                        .filter(|s| s.category.trim().is_empty() != spent)
                                        .fold(Cents::ZERO, |sum, s| sum + tour.amount_in_current(s));
                                    let (counted, uncounted) = (sum(true), sum(false));
                                    (open, counted, uncounted)
                                }));
                                let unit = open_from.with_value(|(_, _, unit)| unit.clone());
                                (!open.is_empty()).then(|| {
                                    let mut said = (t().expenses.open_count)(open.len());
                                    if !counted.is_zero() || uncounted.is_zero() {
                                        said += &format!(" · {} {unit}", money(counted));
                                    }
                                    if !uncounted.is_zero() {
                                        let joint = if counted.is_zero() { " · " } else { " + " };
                                        said += &format!("{joint}{} {}", money(uncounted), uncounted_label(&open));
                                    }
                                    said
                                })
                            }}</span>
                            <button type="button" class="tcn-btn tcn-btn-sm"
                                    on:click=move |_| unfolded.set(Vec::new())>
                                {t().expenses.collapse_all}
                            </button>
                        </Show>
                    </div>

                    {groups
                        .into_iter()
                        .map(|(day, list)| {
                            let day_total: Cents = list
                                .iter()
                                .filter(|s| !s.category.trim().is_empty())
                                .map(|s| tour_here.amount_in_current(s))
                                .sum();
                            let day_other: Cents = list
                                .iter()
                                .filter(|s| s.category.trim().is_empty())
                                .map(|s| tour_here.amount_in_current(s))
                                .sum();
                            let day_label = uncounted_label(&list);
                            let for_day_uncounted = list.clone();
                            let tour_for_day_uncounted = tour_here.clone();
                            let unit = unit_days.clone();
                            let unit_head = unit_days.clone();
                            let tour = tour_here.clone();
                            let tour_for_days = tour_for_days.clone();
                            view! {
                                <div class="tcn-daygroup">
                                    {(!day.is_empty()).then(|| view! {
                                        <div class="tcn-dayhead">
                                            <span>{pretty_day(&day)}</span>
                                            <span class="tcn-daysum">
                                                <crate::explain::Explain what={
                                                    let tour = tour_for_days.clone();
                                                    let label = pretty_day(&day);
                                                    let rows = list.clone();
                                                    Callback::new(move |()| {
                                                        crate::explain::day(&tour, &label, &rows)
                                                    })
                                                }>
                                                    {money(day_total)}
                                                    {(!unit_head.is_empty())
                                                        .then(|| view! { "\u{a0}" {unit_head.clone()} })}
                                                </crate::explain::Explain>
                                                {(!day_other.is_zero()).then(|| view! {
                                                    <span class="tcn-hint">
                                                        "\u{a0}+ "
                                                        <crate::explain::Explain what={
                                                            let tour = tour_for_day_uncounted.clone();
                                                            let rows = for_day_uncounted.clone();
                                                            Callback::new(move |()| {
                                                                crate::explain::uncounted(&tour, &rows)
                                                            })
                                                        }>
                                                            {money(day_other)} " " {day_label}
                                                        </crate::explain::Explain>
                                                    </span>
                                                })}
                                            </span>
                                        </div>
                                    })}
                                    <div class="tcn-list">
                                        {list
                                            .iter()
                                            .map(|s| view! {
                                                <ExpenseRow spending=s.clone() tour=tour.clone()
                                                            unit=unit.clone() dialog=dialog delete=delete
                                                            unfolded=unfolded />
                                            })
                                            .collect_view()}
                                    </div>
                                </div>
                            }
                        })
                        .collect_view()}
                }.into_any()
            }}
        </div>
    }
}

/// The heading over a day's expenses, as the app writes it: "Today", "Yesterday", or
/// "9 Dec 2022". A bare 09.12.2022 is harder to place at a glance, and the two nearest days
/// are the ones somebody is usually looking for.
fn pretty_day(iso: &str) -> String {
    let months = t().expenses.months;
    let (Some(y), Some(m), Some(d)) = (iso.get(0..4), iso.get(5..7), iso.get(8..10)) else {
        return iso.to_owned();
    };
    let today = crate::edit::today();
    let day = &iso[..10.min(iso.len())];
    if day == today {
        return t().expenses.today.to_owned();
    }
    // By the calendar, not 24 hours back: the day the clocks change has 23 hours or 25, and
    // around its midnight that was the day before yesterday, or still today.
    let next = crate::menu::date_after(day, 1);
    if next.is_some() && next == crate::menu::date_after(&today, 0) {
        return t().expenses.yesterday.to_owned();
    }
    let month = m
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=12).contains(n))
        .map(|n| months[n - 1])
        .unwrap_or(m);
    // No leading zero on the day, as the invariant "d MMM yyyy" writes it.
    let d = d.trim_start_matches('0');
    format!("{d} {month} {y}")
}

/// What to call the money in a list that is not spending. The app's three answers: drafts
/// and transfers together are just "uncounted", drafts alone are drafts, and otherwise it is
/// somebody settling up. Naming it is the point - "uncounted" on its own begs the question.
fn uncounted_label(rows: &[Spending]) -> &'static str {
    let un: Vec<&Spending> = rows
        .iter()
        .filter(|s| s.category.trim().is_empty())
        .collect();
    let drafts = un
        .iter()
        .filter(|s| matches!(s.kind, Kind::Draft { counted: false }))
        .count();
    let transfers = un.len() - drafts;
    match (drafts, transfers) {
        (0, _) => t().expenses.settling_up,
        (_, 0) if drafts == 1 => t().expenses.draft,
        (_, 0) => t().expenses.drafts,
        _ => t().expenses.uncounted,
    }
}

/// The first and last day the given expenses fall on, written as the app writes them.
fn span_of(shown: &[Spending]) -> Option<(String, String)> {
    let mut days: Vec<&str> = shown.iter().filter_map(|s| s.day()).collect();
    days.sort();
    let first = days.first()?;
    let last = days.last()?;
    let dotted = |iso: &str| match (iso.get(0..4), iso.get(5..7), iso.get(8..10)) {
        (Some(y), Some(m), Some(d)) => format!("{d}.{m}.{y}"),
        _ => iso.to_owned(),
    };
    Some((dotted(first), dotted(last)))
}

/// The categories the filter row offers, in the order the app puts them in.
///
/// The app sorts them with `OrderBy`, which asks the culture and not the code points:
/// "бухать" comes before "Гнездо" there and after it under a plain byte-order sort, which
/// is how the two lists came to disagree. Folding case in the key is what that difference
/// amounts to on this data.
fn categories_in_order(spendings: &[Spending]) -> Vec<String> {
    let mut cs: Vec<String> = spendings
        .iter()
        .map(|s| s.category.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    cs.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    cs.dedup();
    cs
}

/// Put the expenses in the order the toolbar asks for.
///
/// Sorted the way round that is wanted rather than sorted and then reversed: every expense
/// on a day carries the same stamp, and reversing turns the order they were entered in
/// upside down - which is why one day read one way here and the other way in the app.
/// `sort_by` is stable, so equal keys keep the order the tour stores them in, whichever way
/// the list faces - exactly what `OrderBy` and `OrderByDescending` leave behind.
pub fn order_rows(shown: &mut [Spending], by_amount: bool, newest_first: bool, tour: &Tour) {
    let facing = |ord: std::cmp::Ordering| if newest_first { ord.reverse() } else { ord };
    if by_amount {
        shown.sort_by(|a, b| facing(tour.amount_in_current(a).0.cmp(&tour.amount_in_current(b).0)));
    } else {
        // ISO stamps sort as text - see `Spending::when`.
        shown.sort_by(|a, b| facing(a.when().unwrap_or("").cmp(b.when().unwrap_or(""))));
    }
}

#[component]
fn ExpenseRow(
    spending: Spending,
    tour: Tour,
    unit: String,
    dialog: RwSignal<Option<Dialog>>,
    delete: Callback<Removal>,
    /// Which expense is showing its details; see [`Sifting::unfolded`].
    unfolded: RwSignal<Vec<String>>,
) -> impl IntoView {
    let who = name_of(tour.person(&spending.from));
    // Tapping the expense unfolds what it is - who paid, when, who it is for and what each
    // of them carries, who it leaves out - without opening a form to find out. The edit is
    // a button; the row itself is for reading.
    let my_id = spending.id.as_str().to_owned();
    let is_open = {
        let my_id = my_id.clone();
        Memo::new(move |_| unfolded.with(|u| u.iter().any(|id| *id == my_id)))
    };
    let fold = {
        let my_id = my_id.clone();
        move || {
            unfolded.update(|u| {
                if let Some(at) = u.iter().position(|id| *id == my_id) {
                    u.remove(at);
                } else {
                    u.push(my_id.clone());
                }
            })
        }
    };
    let for_details = spending.clone();
    let tour_for_details = tour.clone();
    let shown = tour.amount_in_current(&spending);
    let original = (spending.currency.id != tour.currency().id && tour.currencies.len() > 1)
        .then(|| format!("{} {}", crate::ui::amount(spending.amount, tour.counts_cents(&spending.currency.id)), spending.currency.name));
    let for_edit = spending.clone();
    let for_delete = spending.clone();
    let for_why = spending.clone();
    let tour_for_why = tour.clone();
    let others = use_context::<crate::others::Others>();
    let lit_id = spending.id.as_str().to_owned();
    let lit = move || others.is_some_and(|o| o.lit(&lit_id));
    // A payment the app recorded reads as a payment; anything a person typed is theirs.
    let description = match crate::ui::as_service_transfer(&spending.description) {
        Some((from, to)) => format!("{from} → {to}"),
        None if spending.description.trim().is_empty() => t().expenses.no_description.to_owned(),
        None => spending.description.clone(),
    };
    let category = spending.category.trim().to_owned();
    // A colour somebody chose marks the row out. What the app writes itself when a payment
    // is recorded - "lightgreen", "lightgray" - is not a choice and does not light up.
    let colour = tc_core::extras::str_of(&spending.extras, crate::edit::COLOUR);
    let marked = crate::ui::is_marked(&colour);
    let mark_style = crate::ui::mark_style(&colour);
    // Who it was for. Almost every expense is for everybody, so saying so on every row is
    // the one thing on the line that never carries information - while the handful that are
    // *not* (the restaurant half the party went to, the wine the children are not drinking)
    // are exactly what somebody scanning the list is looking for. So the common case says
    // nothing and the exception is marked.
    let whose: Vec<String> = match &spending.split {
        Split::Everyone => Vec::new(),
        Split::Equally(to) | Split::ByWeight(to) => {
            let mut names: Vec<String> = to.iter().map(|id| name_of(tour.person(id))).collect();
            names.sort();
            names
        }
    };
    // A payback is for one person by definition - marking that as an exception says
    // nothing. The app names it instead, and so does this.
    let service = crate::ui::as_service_transfer(&spending.description).map(|_| {
        if spending.description.starts_with("Family ") {
            t().expenses.inside_family
        } else {
            t().expenses.payback
        }
    });
    let some_of_them = !whose.is_empty() && service.is_none();
    // And the common case says so too, quietly: in the grey line with the payer, not on a
    // chip. It is the answer to a question somebody does ask - "is this one everybody's?" -
    // and the row should not make them open the expense to find out. Where it does not
    // belong is beside the exceptions, competing with them for the eye.
    let everyone = whose.is_empty() && service.is_none();
    // Two names fit on a row; nine do not, and "4 of 9" is the thing worth knowing at a
    // glance anyway. The full list is on the row's tooltip either way.
    let equally = matches!(spending.split, Split::Equally(_)) && whose.len() > 1;
    let for_chip = match whose.len() {
        0 => String::new(),
        1..=2 => (t().expenses.for_names)(&whose.join(", ")),
        n => (t().expenses.for_n_of)(n, tour.persons.len()),
    };
    // By weight is the rule; equal shares are the exception, and the chip says so - the
    // app marks them the same way.
    let for_chip = if equally {
        format!("{for_chip} · {}", t().expenses.equally)
    } else {
        for_chip
    };
    let for_title = if some_of_them {
        let mut why = (t().expenses.for_hint)(&whose.join(", "));
        if whose.len() == 1 {
            why = (t().expenses.alone_hint)(&whose[0]);
        } else if matches!(&spending.split, Split::Equally(_)) {
            why.push_str(t().expenses.split_equally);
        }
        why
    } else {
        String::new()
    };

    // Green for a payback, cyan for a transfer inside a family - the app's own colours, on
    // the row rather than only in a chip. A row the calculator wrote for itself is the one
    // kind of line in the list that is not somebody's expense, and that is worth seeing
    // without reading.
    let family = service == Some(t().expenses.inside_family);
    view! {
        <div class="tcn-settle"
             class:tcw-kind=move || service.is_some()
             class:tcw-payback=move || service.is_some() && !family
             class:tcw-family=move || family
             class:tcw-lit=lit
             class:tcw-unfolded=move || is_open.get()
             class:tcn-sp-marked=move || marked style=mark_style>
            <div class="tcn-settle-flow tcw-unfold" role="button" tabindex="0"
                 aria-expanded=move || is_open.get().to_string()
                 title=t().expenses.details
                 on:click={
                     let fold = fold.clone();
                     move |_| fold()
                 }
                 on:keydown={
                     let fold = fold.clone();
                     move |ev: leptos::ev::KeyboardEvent| {
                         if ev.key() == "Enter" || ev.key() == " " {
                             ev.prevent_default();
                             fold();
                         }
                     }
                 }>
                <Avatar name=who.clone() />
                // Who paid on a line of its own under the description: after it, a long one cut
                // "др пиво, хлеб, молоко, всякая со…" and the payer with it, who was then only
                // initials on the avatar; and beside it, the description shrank to "др …".
                // Unfolded, the description is whole - see index.html.
                <span class="tcn-settle-who tcw-sp-title">
                    <span class="tcw-sp-what" title=description.clone()>{description.clone()}</span>
                    <small class="tcn-hint tcw-sp-payer">
                        {who.clone()}
                        {everyone.then(|| t().expenses.for_everyone)}
                    </small>
                </span>
                // Outside the name, not inside it: that span ellipsises a long description,
                // and a chip put in with it is the first thing the ellipsis eats.
                {service.map(|what| view! {
                    <span class="tcn-chip" style="flex:0 0 auto">{what}</span>
                })}
                {(!category.is_empty()).then(|| view! {
                    <span class="tcn-chip tcn-chip-primary" style="flex:0 0 auto">
                        {category.clone()}
                    </span>
                })}
                {some_of_them.then(|| view! {
                    <span class="tcn-chip tcn-chip-amber tcw-for-chip" style="flex:0 0 auto"
                          title=for_title.clone()>
                        {for_chip.clone()}
                        <span class="tcw-caret" aria-hidden="true">
                            {move || if is_open.get() { "▴" } else { "▾" }}
                        </span>
                    </span>
                })}
            </div>
            <div class="tcn-settle-amount">
                <crate::explain::Explain what={
                    let tour = tour_for_why.clone();
                    let s = for_why.clone();
                    Callback::new(move |()| crate::explain::spending(&tour, &s))
                }>
                    {money(shown)}
                    {(!unit.is_empty()).then(|| view! { <small>"\u{a0}" {unit}</small> })}
                </crate::explain::Explain>
                {original.map(|o| view! { <small class="tcn-hint">" (" {o} ")"</small> })}
                <button type="button" class="tcn-btn tcn-btn-sm" style="margin-left:10px"
                        on:click=move |_| dialog.set(Some(
                            Dialog::Spending(SpendingDraft::of(&for_edit))))>
                    {t().expenses.edit}
                </button>
                <button type="button" class="tcn-btn tcn-btn-sm tcn-btn-danger"
                        on:click={
                            let s = for_delete.clone();
                            move |_| delete.run(Removal::Spending(s.clone()))
                        }>
                    "✕"
                </button>
            </div>
            <Show when=move || is_open.get()>
                <div class="tcw-details">
                    <ExpenseDetails tour=tour_for_details.clone() spending=for_details.clone() />
                </div>
            </Show>
        </div>
    }
}

/// What an unfolded expense says: who paid and when on one line, then each share once with
/// the names that carry it, then who is not in it.
#[component]
fn ExpenseDetails(tour: Tour, spending: Spending) -> impl IntoView {
    let payer = name_of(tour.person(&spending.from));
    let mut meta: Vec<String> = vec![crate::explain::pretty_stamp(
        spending.when().unwrap_or_default(),
    )];
    if !spending.category.trim().is_empty() {
        meta.push(spending.category.trim().to_owned());
    }
    if tour.currencies.len() > 1 && spending.currency.id != tour.currency().id {
        meta.push((t().expenses.entered_as)(&crate::ui::amount(spending.amount, tour.counts_cents(&spending.currency.id)), &spending.currency.name));
    }
    if let tc_core::Kind::Draft { counted } = spending.kind {
        meta.push(if counted { t().expenses.draft_counted } else { t().expenses.draft_not_counted }.to_owned());
    }
    let (groups, left_out) = crate::explain::share_groups(&tour, &spending);
    let how = match &spending.split {
        Split::Everyone => t().expenses.everyone_by_weight.to_owned(),
        Split::Equally(_) => (t().expenses.n_of_equally)(groups.iter().map(|g| g.names.len()).sum::<usize>(), tour.persons.len()),
        Split::ByWeight(_) => (t().expenses.n_of_by_weight)(groups.iter().map(|g| g.names.len()).sum::<usize>(), tour.persons.len()),
    };

    view! {
        <div class="tcw-det-meta">
            <b>{payer}</b>{t().expenses.paid} {meta.join(" · ")}
        </div>
        <div class="tcw-det-how">{how}</div>
        <div class="tcw-shares">
            {groups
                .into_iter()
                .map(|g| {
                    let each = g.names.len() > 1;
                    view! {
                        <span class="tcw-share-amt">{money(g.share)}</span>
                        <span class="tcw-share-names">
                            {(each || g.weight.is_some()).then(|| view! {
                                <span class="tcw-share-tag">
                                    {each.then_some(t().expenses.each)}
                                    {(each && g.weight.is_some()).then_some(" · ")}
                                    {g.weight.map(|w| format!("w{w}"))}
                                </span>
                            })}
                            {g.names.join(", ")}
                        </span>
                    }
                })
                .collect_view()}
        </div>
        {(!left_out.is_empty()).then(|| view! {
            <div class="tcw-det-out">{t().expenses.not_in_it} {left_out.join(", ")}</div>
        })}
    }
}

/// Where the money went: by category or by person, with the per-person and per-day figures
/// the app shows.
///
/// No pie chart. The C# version draws one; it is the part of that screen that carries the
/// least and would cost the most here, so the numbers are drawn as bars instead - same
/// information, no library.
#[component]
fn StatsTab(
    tour: Tour,
    spendings: Vec<Spending>,
    unit: String,
    sifting: Sifting,
    tab: RwSignal<Tab>,
) -> impl IntoView {
    // What the reader has chosen on the ring - a category, a head of several, or a person -
    // and which of them we are inside, if any. Both live with the page rather than in the
    // chart: the totals below are the other half of the same question, and an edit made
    // from this screen must not answer by clearing it.
    let by_category = sifting.by_category;
    let chosen = sifting.ring;
    let drill = sifting.drill;
    // The tour's own length, which the tour dialog sets - not the span of the expenses.
    // They are different questions: a trip is eight days whether or not anybody spent
    // anything on the middle three. Four is the app's fallback for a tour that never had
    // one, and the box stays editable because trying another number is the point of the
    // per-day figure.
    let days = RwSignal::new(
        tc_core::extras::int_of(&tour.extras, tc_core::extras::DURATION)
            .filter(|d| *d > 0)
            // Five, because that is what the C# model defaults `Duration` to when a tour
            // has never had one written down - not the four the component falls back to,
            // which it only reaches for a tour that stored a zero. Four here made every
            // per-day figure disagree with the app's by a quarter.
            .unwrap_or(5)
            .to_string(),
    );

    // Only what counts as spending: a payback moves money without anybody spending it, and
    // an expense with no category is not in the statistics at all.
    let counted: Vec<Spending> = spendings
        .iter()
        .filter(|s| !s.category.trim().is_empty())
        .cloned()
        .collect();

    let total_weight = match tour.persons.iter().map(|p| p.weight as i64).sum::<i64>() {
        0 => 100,
        w => w,
    };

    let by_cat = group_by(&counted, &tour, |s, _| s.category.trim().to_owned());
    let by_person = group_by(&counted, &tour, |s, t| name_of(t.person(&s.from)));

    // A "full share" person: a parent if there are children, otherwise the lightest weight
    // anybody carries. What "per person" is per.
    let adult = tour
        .persons
        .iter()
        .find(|p| p.parent.is_some())
        .and_then(|child| child.parent.as_ref())
        .and_then(|id| tour.person(id))
        .map(|p| p.weight as i64)
        .or_else(|| {
            tour.persons
                .iter()
                .map(|p| p.weight as i64)
                .filter(|w| *w > 0)
                .min()
        })
        .unwrap_or(100);

    // Memos rather than closures: they are read from a dozen places in the view, and a
    // closure read twice is a closure moved twice.
    // What the cards are about. A category, or all of them - and in the by-person view
    // always all of them: "per person" of what one person paid is not a number anybody
    // wants, and the title below says which it is rather than leaving it to be guessed.
    let filter = Memo::new(move |_| {
        if by_category.get() {
            chosen.get()
        } else {
            String::new()
        }
    });

    let for_total = counted.clone();
    let tour_for_total = tour.clone();
    let cat_total = Memo::new(move |_| {
        let chosen = filter.get();
        Cents(
            for_total
                .iter()
                .filter(|s| crate::chart::matches(&chosen, &s.category))
                .map(|s| tour_for_total.amount_in_current(s).0)
                .sum(),
        )
    });

    let for_weight = counted.clone();
    let tour_for_weight = tour.clone();
    let per_person = Memo::new(move |_| {
        let chosen = filter.get();
        // The weight the money was split across, averaged over the expenses it covers.
        // "Per person" for something only three people shared is not the figure it is for
        // something the whole tour did.
        let weights: Vec<i64> = for_weight
            .iter()
            .filter(|s| crate::chart::matches(&chosen, &s.category))
            .map(|s| match &s.split {
                Split::Everyone => tour_for_weight.persons.iter().map(|p| p.weight as i64).sum(),
                Split::Equally(to) | Split::ByWeight(to) => to
                    .iter()
                    .filter_map(|id| tour_for_weight.person(id))
                    .map(|p| p.weight as i64)
                    .sum(),
            })
            .collect();
        // With nothing chosen the answer is the tour's own weight, not the average of how
        // its expenses happened to be split - that is the app's rule, and taking the average
        // here put "per person" out by a tenth without anything on screen looking wrong.
        let weight = if chosen.is_empty() || weights.is_empty() {
            total_weight
        } else {
            (weights.iter().sum::<i64>() as f64 / weights.len() as f64).round() as i64
        };
        let weight = if weight == 0 { 100 } else { weight };
        Cents(cat_total.get().0 * adult / weight)
    });
    let per_day = Memo::new(move |_| {
        let d = days.get().trim().parse::<i64>().unwrap_or(1).max(1);
        Cents(per_person.get().0 / d)
    });

    // The same amount seen in another of the tour's currencies. The tour's own rates, which
    // are the authority - the ones stored on a spending go stale.
    // Name, rate, and whether it is the one the tour is being read in - the app marks that
    // column, and without the mark the table is four numbers with nothing to hold on to.
    let current_id = tour.current_currency.clone();
    // Each column: a currency's name, what one of its stored units is worth (a cent, where it
    // has cents - worths are per whole unit), whether it is the one read in, and its cents.
    let rates: Vec<(String, f64, bool, bool)> = {
        let mut list: Vec<(String, f64, bool, bool)> = tour
            .currencies
            .iter()
            .map(|c| {
                let unit = c.rate as f64 / c.stored_per_whole() as f64;
                (c.name.clone(), unit, c.id == current_id, c.with_cents())
            })
            .collect();
        list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        list
    };
    let current_unit = tour.currency().rate as f64 / tour.currency().stored_per_whole() as f64;
    let multi = tour.currencies.len() > 1;
    let in_currency = move |amount: Cents, unit: f64| {
        if unit == 0.0 {
            Cents::ZERO
        } else {
            // Rounded, not truncated: the C# does this in floating point and rounds when it
            // prints, and a cent of difference in a table beside the other client is the
            // kind of thing that makes somebody doubt both.
            Cents((amount.0 as f64 * current_unit / unit).round() as i64)
        }
    };

    // What the ring shows: the categories folded by head, or the people - and, once the
    // reader has gone into one, what is inside that one. Inside a category, rows are named
    // by their tail: the crumb above already says "Food".
    let for_rows = counted.clone();
    let tour_for_rows2 = tour.clone();
    let cats = by_cat.clone();
    let people = by_person.clone();
    let rows = move || {
        let inside = drill.get();
        match (by_category.get(), inside) {
            (true, None) => crate::chart::by_head(&cats),
            (true, Some(head)) => cats
                .iter()
                .filter(|(name, _)| crate::chart::head_of(name) == head)
                .map(|(name, amount)| {
                    crate::chart::Row::leaf(
                        name.clone(),
                        crate::chart::tail_of(name),
                        *amount,
                    )
                })
                .collect(),
            (false, None) => people
                .iter()
                .map(|(who, amount)| {
                    // What one person's money went on, carried with them: choosing them
                    // divides their arc into it, and the chevron gives it the whole circle.
                    let theirs: Vec<crate::chart::Row> =
                        categories_of(&for_rows, &tour_for_rows2, who)
                            .into_iter()
                            .map(|(name, amount)| {
                                crate::chart::Row::leaf(name.clone(), name, amount)
                            })
                            .collect();
                    crate::chart::Row {
                        key: who.clone(),
                        label: who.clone(),
                        amount: *amount,
                        inside: if theirs.len() > 1 { theirs } else { Vec::new() },
                    }
                })
                .collect(),
            (false, Some(who)) => categories_of(&for_rows, &tour_for_rows2, &who)
                .into_iter()
                // Their categories as they are, not folded by head: what one person's money
                // went on is the question, and folding "Food / lunch" and "Food / dinner"
                // back into "Food" is how it stops being answered. One level, too - the
                // crumb says whose money this is, and a second would need a second crumb to
                // climb back out of.
                .map(|(name, amount)| crate::chart::Row::leaf(name.clone(), name, amount))
                .collect(),
        }
    };
    let leave = Callback::new(move |()| {
        drill.set(None);
        chosen.set(String::new());
    });
    // "Food / restaurant 2 500" - and then the expenses that make it up. A head stands for
    // everything under it, so choosing "Food" lights up every "Food / …" chip on the other
    // tab, and "Food" on its own if there is one: the same `matches` the totals here use.
    let every_category: Vec<String> = {
        let mut all: Vec<String> = counted.iter().map(|s| s.category.trim().to_owned()).collect();
        all.sort();
        all.dedup();
        all
    };
    let expenses_filter = sifting.chosen;
    let expenses_search = sifting.search;
    let show = Callback::new(move |key: String| {
        expenses_filter.set(crate::chart::categories_under(&key, &every_category));
        // A search left in the box would hide some of what was asked for.
        expenses_search.set(String::new());
        tab.set(Tab::Expenses);
        crate::ui::scroll_to_tabs();
    });
    let enter = Callback::new(move |key: String| {
        drill.set(Some(key));
        chosen.set(String::new());
    });
    let nothing = counted.is_empty();
    let unit_for_pie = unit.clone();
    let unit_for_cards = unit.clone();
    let rates_for_table = rates.clone();

    view! {
        <div class="tcn-section">
            <div class="tcn-toolbar">
                // Changing what the ring is about starts from the top of it. Otherwise
                // switching while inside "Food" asked the other view for the inside of a
                // person by that name, and drew an empty circle.
                <span class="tcn-chip tcn-filter-chip" class:is-on=move || by_category.get()
                      on:click=move |_| {
                          by_category.set(true);
                          drill.set(None);
                          chosen.set(String::new());
                      }>{t().balance.by_category}</span>
                <span class="tcn-chip tcn-filter-chip" class:is-on=move || !by_category.get()
                      on:click=move |_| {
                          by_category.set(false);
                          drill.set(None);
                          chosen.set(String::new());
                      }>{t().balance.by_person}</span>
            </div>

            {if nothing {
                view! {
                    <div class="tcn-empty">
                        <span class="tcn-empty-icon">"📊"</span>
                        <div class="tcn-empty-title">{t().balance.nothing_to_chart}</div>
                        <div>{t().balance.nothing_to_chart_hint}</div>
                    </div>
                }.into_any()
            } else {
                view! {
                    {move || view! {
                        <crate::chart::Composition rows=rows() unit=unit_for_pie.clone()
                                                   chosen=chosen crumb=drill.get()
                                                   into=enter out=leave
                                                   // By person, the rows are people - and
                                                   // inside one, their categories, which the
                                                   // expense filter cannot narrow to them.
                                                   show=by_category.get().then_some(show) />
                    }}

                    <div class="tcn-section-title" style="margin-top:14px">
                        {t().balance.totals}
                        {move || {
                            let what = filter.get();
                            if what.is_empty() {
                                t().balance.everything.to_owned()
                            } else {
                                what
                            }
                        }}
                    </div>

                    <div class="tcn-statgrid">
                        <div class="tcn-statcard">
                            <div class="tcn-statcard-label">{t().balance.total}</div>
                            <div class="tcn-statcard-value">
                                {move || money(cat_total.get())}
                                <small>"\u{a0}" {unit_for_cards.clone()}</small>
                            </div>
                        </div>
                        <div class="tcn-statcard">
                            <div class="tcn-statcard-label">{(t().balance.per_person_w)(adult as i64)}</div>
                            <div class="tcn-statcard-value">
                                {move || money(per_person.get())}
                                <small>"\u{a0}" {unit_for_cards.clone()}</small>
                            </div>
                        </div>
                        <div class="tcn-statcard">
                            <div class="tcn-statcard-label">{t().balance.per_person_day}</div>
                            <div class="tcn-statcard-value">
                                {move || money(per_day.get())}
                                <small>"\u{a0}" {unit_for_cards.clone()}</small>
                            </div>
                            <div class="tcn-statcard-extra">
                                {t().balance.over}
                                <input class="tcn-input tcn-daysinput" type="number" min="1" max="50"
                                       prop:value=move || days.get()
                                       on:input=move |ev| days.set(event_target_value(&ev)) />
                                {t().balance.days}
                            </div>
                        </div>
                    </div>

                    {multi.then(|| {
                        let rates = rates_for_table.clone();
                        let head = rates.clone();
                        let total_row = rates.clone();
                        let person_row = rates.clone();
                        let day_row = rates;
                        view! {
                            <div class="tcn-card tcn-scroll-x" style="margin-top:12px">
                                <table class="tcn-ratetable">
                                    <thead>
                                        <tr>
                                            <th></th>
                                            {head
                                                .into_iter()
                                                .map(|(name, _, main, _)| view! {
                                                    <th class:is-main=main>{name}</th>
                                                })
                                                .collect_view()}
                                        </tr>
                                    </thead>
                                    <tbody>
                                        <tr>
                                            <td>{t().balance.total}</td>
                                            {total_row
                                                .into_iter()
                                                .map(|(_, unit, _, cents)| view! {
                                                    <td>{move || crate::ui::amount(in_currency(cat_total.get(), unit), cents)}</td>
                                                })
                                                .collect_view()}
                                        </tr>
                                        <tr>
                                            <td>{t().balance.per_person}</td>
                                            {person_row
                                                .into_iter()
                                                .map(|(_, unit, _, cents)| view! {
                                                    <td>{move || crate::ui::amount(in_currency(per_person.get(), unit), cents)}</td>
                                                })
                                                .collect_view()}
                                        </tr>
                                        <tr>
                                            <td>{t().balance.per_day}</td>
                                            {day_row
                                                .into_iter()
                                                .map(|(_, unit, _, cents)| view! {
                                                    <td>{move || crate::ui::amount(in_currency(per_day.get(), unit), cents)}</td>
                                                })
                                                .collect_view()}
                                        </tr>
                                    </tbody>
                                </table>
                            </div>
                        }
                    })}
                }.into_any()
            }}
        </div>
    }
}

thread_local! {
    /// Which tab the reader was on, and which tour it was.
    ///
    /// Above the page rather than in it, because switching between the roomy and the small
    /// interface builds the page again from nothing - and did it by putting the reader back
    /// on Expenses. Somebody who opens Balance and switches interface to read it wants
    /// Balance in the other one, not the expense list.
    ///
    /// Only for as long as the app is open: a reload starts the tour where it opens.
    static LAST_TAB: std::cell::RefCell<Option<(String, Tab)>> =
        const { std::cell::RefCell::new(None) };
}

/// The tab this tour was left on, if it is still the tour that was left.
fn tab_left_on(tour: &str) -> Option<Tab> {
    LAST_TAB.with(|last| {
        last.borrow()
            .as_ref()
            .filter(|(was, _)| was == tour)
            .map(|(_, tab)| *tab)
    })
}

fn leaving_tab(tour: &str, tab: Tab) {
    LAST_TAB.with(|last| *last.borrow_mut() = Some((tour.to_owned(), tab)));
}

/// The address of a tour's tab - what the address bar shows while it is open. The app's
/// own names where it had them (`persons`, `spendings`), so its old links still land.
pub fn address_of(tour: &str, tab: Tab, view: crate::menu::View) -> String {
    format!("/tour/{tour}/{}", tab_address(tab, view))
}

/// A tab as an address ends - and the Food tab with its view: `menu/shopping`.
pub fn tab_address(tab: Tab, view: crate::menu::View) -> String {
    match tab {
        Tab::Menu => format!("{}/{}", tab_part(tab), view.part()),
        other => tab_part(other).to_owned(),
    }
}

/// How a tab is named at the end of an address - the tour's own, and a share link's.
pub fn tab_part(tab: Tab) -> &'static str {
    match tab {
        Tab::Balance => "balance",
        Tab::People => "persons",
        Tab::Expenses => "spendings",
        Tab::Stats => "stats",
        Tab::Menu => "menu",
    }
}

/// Which tab an address asks for.
pub fn tab_of(landing: crate::Landing) -> Tab {
    match landing {
        crate::Landing::People => Tab::People,
        crate::Landing::Expenses | crate::Landing::AddSpending => Tab::Expenses,
        crate::Landing::Stats => Tab::Stats,
        crate::Landing::Balance => Tab::Balance,
        crate::Landing::Menu(_) => Tab::Menu,
        // Until the tour is here to say. It never shows: the tab is settled the moment
        // there is a tour to settle it from, cached copy included.
        crate::Landing::Unsaid => Tab::People,
    }
}

/// Which tab a tour opens on when the address did not say.
///
/// A tour being settled up opens on the payments, because that is the whole of what anybody
/// is doing with it. Any other one opens on the people: during a trip a tour is opened to
/// see who owes what - and who had better pay next - far more often than to read through the
/// expenses, which are a tab away. The app opens it on the expenses, and the first thing its
/// readers did was switch away from them.
///
/// Archived does not come into it. The app asks
/// `(RawTour.IsFinalizing && !RawTour.IsArchived)` (`TourPageNew.razor:339`), so an archived
/// tour still being settled opened on the expenses - while the list beside it showed the
/// amber "settling up" chip, which ignores archiving. Two screens, two answers about one
/// tour, and the first person to meet it read the page as broken.
///
/// Here archiving means one thing only: **the tour is out of the default list**. Inside a
/// tour it decides nothing; the badge in the header says it is archived and that is all.
/// The second deliberate departure from the app, after the settlement threshold.
pub fn opens_on(tour: &Tour) -> Tab {
    // A menu template has nobody on it: the catalogue is the whole of it.
    if crate::menu::is_template(tour) {
        Tab::Menu
    } else if tc_core::extras::bool_of(&tour.extras, tc_core::extras::FINALIZING) {
        Tab::Balance
    } else {
        Tab::People
    }
}

/// What one person's money went on, as categories and amounts.
fn categories_of(counted: &[Spending], tour: &Tour, who: &str) -> Vec<(String, Cents)> {
    let theirs: Vec<Spending> = counted
        .iter()
        .filter(|s| name_of(tour.person(&s.from)) == who)
        .cloned()
        .collect();
    group_by(&theirs, tour, |s, _| s.category.trim().to_owned())
}

/// Adds the spendings up under whatever key the caller picks, largest first.
fn group_by(
    spendings: &[Spending],
    tour: &Tour,
    key: impl Fn(&Spending, &Tour) -> String,
) -> Vec<(String, Cents)> {
    let mut rows: Vec<(String, Cents)> = Vec::new();
    for s in spendings {
        let k = key(s, tour);
        let amount = tour.amount_in_current(s);
        match rows.iter_mut().find(|(label, _)| label == &k) {
            Some((_, sum)) => *sum += amount,
            None => rows.push((k, amount)),
        }
    }
    rows.sort_by_key(|(_, amount)| -amount.0);
    rows
}


#[component]
fn BalanceTab(
    tour: Tour,
    /// Recording one of these as paid is an edit like any other.
    apply: Callback<Operation>,
    /// Every suggested payment, including the ones too small to show: the summary needs to
    /// see them to decide who has anything left to pay.
    all_for_summary: Vec<Transfer>,
    between: Vec<Transfer>,
    family: Vec<Transfer>,
    unit: String,
) -> impl IntoView {
    let name_by = {
        let tour = tour.clone();
        move |id: &PersonId| name_of(tour.person(id))
    };
    // The whole settlement, dust and all: `settlement_summary` applies the app's own
    // rule for what counts and what is too small to mention.
    let threshold = crate::settings::threshold(&tour);
    let rows = settlement_summary(&tour, &all_for_summary, threshold);
    // What the settlement worked out and the screen does not show: payments smaller than
    // the threshold. They are why a tour can say "everyone is settled up" and still have
    // somebody sitting on a balance - the balance adds them up, the list leaves them out,
    // and side by side that reads as a contradiction. So they are named.
    let dust: Vec<Transfer> = {
        let (_, between_all) = tc_core::split_family(&all_for_summary);
        between_all
            .into_iter()
            .filter(|t| {
                let shown = tour.convert(t.amount, &t.currency);
                shown.0 != 0 && shown.abs() <= threshold
            })
            .cloned()
            .collect()
    };
    let dust_total: Cents = dust
        .iter()
        .map(|t| tour.convert(t.amount, &t.currency).abs())
        .sum();
    let dust_rows = dust.clone();
    let dust_open = RwSignal::new(false);
    // Its own copies, because the block that draws them outlives the one that names them.
    let tour_for_dust = tour.clone();
    let names_for_dust = {
        let tour = tour.clone();
        move |id: &PersonId| name_of(tour.person(id))
    };
    let unit_for_dust = unit.clone();
    let balances_for_bal = tc_core::calculate(&tour, tc_core::Options::default());
    let tour_for_bal = tour.clone();
    let all_for_bal = all_for_summary.clone();
    let has_real = tour.spendings.iter().any(|s| s.kind == Kind::Real);
    let names_for_rows = name_by.clone();
    let unit_for_rows = unit.clone();

    view! {
        <div class="tcn-section">
            {
                let unit = unit.clone();
                let name_by = name_by.clone();
                if between.is_empty() {
                    view! {
                        <div class="tcn-allsettled">
                            <div class="tcn-allsettled-icon">"🎉"</div>
                            <div class="tcn-allsettled-title">{t().balance.all_settled}</div>
                            <div class="tcn-allsettled-sub">
                                {if !has_real {
                                    t().balance.first_expense.to_owned()
                                } else if dust.is_empty() {
                                    t().balance.no_payments_left.to_owned()
                                } else {
                                    // The balances below are not zero, and this is why -
                                    // as long as there are any. A reader who has raised the
                                    // threshold high enough has none, and then there is
                                    // nothing to point at.
                                    (t().balance.dust)(
                                        dust.len(),
                                        &crate::ui::money_in(threshold, &unit_for_dust),
                                        &crate::ui::money_in(dust_total, &unit_for_dust),
                                        !rows.is_empty(),
                                    )
                                }}
                            </div>
                            <Show when=move || !dust.is_empty()>
                                <button type="button" class="tcn-btn tcn-btn-sm"
                                        style="margin-top:10px"
                                        on:click=move |_| dust_open.update(|o| *o = !*o)>
                                    {move || if dust_open.get() {
                                        t().balance.hide_small
                                    } else {
                                        t().balance.show_small
                                    }}
                                </button>
                            </Show>
                        </div>
                        <Show when=move || dust_open.get()>
                            <div class="tcn-list" style="margin-top:12px">
                                {transfer_rows(&tour_for_dust, &dust_rows, &names_for_dust,
                                               &unit_for_dust, Some(apply))}
                            </div>
                        </Show>
                    }.into_any()
                } else {
                    view! {
                        <div class="tcn-section-title">
                            {t().balance.who_pays_whom} " " <span class="tcn-count">{between.len()}</span>
                        </div>
                        <div class="tcn-hint" style="margin: -4px 2px 10px 2px">
                            {t().balance.not_paid_yet}
                        </div>
                        <div class="tcn-list">
                            {transfer_rows(&tour, &between, &name_by, &unit, Some(apply))}
                        </div>
                    }.into_any()
                }
            }

            {
                let unit = unit.clone();
                let name_by = name_by.clone();
                // Folded away to start with, as in the app. Who inside a family owes whom is
                // the household's own arithmetic; the list people came for is the one above.
                let open = RwSignal::new(false);
                (!family.is_empty()).then(move || view! {
                    <div class="tcn-section-title" style="margin-top:18px">
                        <span class="tcn-btn tcn-btn-ghost tcn-btn-sm"
                              on:click=move |_| open.update(|o| *o = !*o)>
                            {move || if open.get() {
                                view! { <crate::icon::Icon name="chevron-down" /> }
                            } else {
                                view! { <crate::icon::Icon name="chevron-right" /> }
                            }}
                            {t().balance.inside_families}
                        </span>
                        <span class="tcn-count">{family.len()}</span>
                    </div>
                    // No button on the rows: a payment between a child and whoever pays for
                    // them is family business, and the app does not offer to record it either.
                    <Show when=move || open.get()>
                        <div class="tcn-list">
                            {transfer_rows(&tour, &family, &name_by, &unit, None)}
                        </div>
                    </Show>
                })
            }

            {(!rows.is_empty()).then(|| {
                // The bar is drawn to the largest balance, so the widths compare.
                let scale = rows.iter().map(|(_, a)| a.abs().0).max().unwrap_or(1).max(1);
                view! {
                    <div class="tcn-section-title" style="margin-top:18px">{t().balance.balances}</div>
                    <div class="tcn-card" style="padding: 12px;">
                        {rows
                            .iter()
                            .map(|(who_id, amount)| {
                                let who = names_for_rows(who_id);
                                let unit_for_bal = unit_for_rows.clone();
                                let owes = amount.0 > 0;
                                let shown = amount.abs();
                                let width = (shown.0 as f64 / scale as f64 * 100.0).round();
                                view! {
                                    <div style="margin-bottom: 12px;">
                                        <div class="tcn-bal-row">
                                            <Avatar name=who.clone() />
                                            <span class="tcn-bal-name">{who.clone()}</span>
                                            <span class=if owes { "tcn-bal-amount tcn-neg" } else { "tcn-bal-amount tcn-pos" }>
                                                <crate::explain::Explain what={
                                                    let t = tour_for_bal.clone();
                                                    let id = who_id.clone();
                                                    let b = balances_for_bal.clone();
                                                    let all = all_for_bal.clone();
                                                    Callback::new(move |()| match t.person(&id) {
                                                        Some(p) => crate::explain::person_balance(&t, p, &b, &all),
                                                        None => crate::explain::Explanation::new(crate::i18n::t().people.balance),
                                                    })
                                                }>
                                                    {if owes { t().people.owes } else { t().people.gets }} " "
                                                    {money(shown)}
                                                    {(!unit_for_bal.is_empty()).then(|| view! { <small>"\u{a0}" {unit_for_bal.clone()}</small> })}
                                                </crate::explain::Explain>
                                            </span>
                                        </div>
                                        <div class="tcn-balancebar">
                                            <div class="tcn-balancebar-neg">
                                                {(!owes).then(|| view! { <i style=format!("width:{width}%")></i> })}
                                            </div>
                                            <div class="tcn-balancebar-mid"></div>
                                            <div class="tcn-balancebar-pos">
                                                {owes.then(|| view! { <i style=format!("width:{width}%")></i> })}
                                            </div>
                                        </div>
                                    </div>
                                }
                            })
                            .collect_view()}
                        // Which side of the middle line means what. Two words, and without
                        // them the bar is a decoration.
                        <div style="display:flex; justify-content:space-between; font-size:11px;
                                    color: var(--tcn-faint); text-transform:uppercase;
                                    letter-spacing:.5px;">
                            <span>{t().balance.gets_back}</span>
                            <span>{t().balance.owes_money}</span>
                        </div>
                    </div>
                }
            })}
        </div>
    }
}

fn transfer_rows(
    tour: &Tour,
    list: &[Transfer],
    name_by: &impl Fn(&PersonId) -> String,
    unit: &str,
    // Where "this has happened" goes, if the row may say so. Family payments settle
    // themselves and are shown without the button, as in the app.
    paid: Option<Callback<Operation>>,
) -> impl IntoView {
    let balances = tc_core::calculate(tour, tc_core::Options::default());
    list.iter()
        .map(|t| {
            let tour_for_why = tour.clone();
            let balances = balances.clone();
            let from = name_by(&t.from);
            let to = name_by(&t.to);
            let unit = unit.to_owned();
            let recording = t.clone();
            view! {
                <div class="tcn-settle">
                    <div class="tcn-settle-flow">
                        <Avatar name=from.clone() />
                        <span class="tcn-settle-who">{from.clone()}</span>
                        <span class="tcn-settle-arrow">"→"</span>
                        <Avatar name=to.clone() />
                        <span class="tcn-settle-who">{to.clone()}</span>
                    </div>
                    <div class="tcn-settle-amount">
                        <crate::explain::Explain what={
                            let tour = tour_for_why.clone();
                            let t = recording.clone();
                            let balances = balances.clone();
                            Callback::new(move |()| crate::explain::transfer(&tour, &t, &balances))
                        }>
                            {money(recording.amount)}
                            {(!unit.is_empty()).then(|| view! { <small>"\u{a0}" {unit}</small> })}
                        </crate::explain::Explain>
                    </div>
                    {paid.map(|apply| {
                        let from = from.clone();
                        let to = to.clone();
                        let amount = money(recording.amount);
                        view! {
                            <button type="button" class="tcn-btn tcn-btn-sm"
                                    title=crate::i18n::t().balance.mark_paid_hint
                                    on:click=move |_| {
                                        // Recording a payment is not undoable in one click -
                                        // it becomes an ordinary entry in the list - so it
                                        // asks first, naming what it is about to write down.
                                        let question = (crate::i18n::t().balance.mark_paid_question)(&from, &to, &amount);
                                        let agreed = web_sys::window()
                                            .and_then(|w| w.confirm_with_message(&question).ok())
                                            .unwrap_or(false);
                                        if !agreed {
                                            return;
                                        }
                                        let mut draft = crate::edit::PaymentDraft::of(&recording);
                                        // The id is settled here, so replaying the queued
                                        // operation twice records one payment.
                                        draft.id = Some(tc_core::SpendingId::new(crate::edit::new_id()));
                                        apply.run(Operation::RecordPayment(draft));
                                    }>
                                {crate::i18n::t().balance.mark_paid}
                            </button>
                        }
                    })}
                </div>
            }
        })
        .collect_view()
}

#[component]
fn TabButton(
    tab: RwSignal<Tab>,
    mine: Tab,
    label: &'static str,
    /// Absent where a number would mean nothing - "Stats 0" says only that nobody thought
    /// about it.
    count: Option<usize>,
) -> impl IntoView {
    view! {
        <button type="button" role="tab" class="tcn-tab"
                class:is-active=move || tab.get() == mine
                aria-selected=move || (tab.get() == mine).to_string()
                on:click=move |_| tab.set(mine)>
            {label}
            {count.map(|c| view! { " " <span class="tcn-tab-badge">{c}</span> })}
        </button>
    }
}

#[component]
fn Metric(
    label: &'static str,
    value: String,
    unit: String,
    /// Tapping the figure opens the working behind it.
    what: Callback<(), crate::explain::Explanation>,
) -> impl IntoView {
    view! {
        <div class="tcn-metric">
            <div class="tcn-metric-label">{label}</div>
            <div class="tcn-metric-value">
                <crate::explain::Explain what=what>
                    {value}
                    {(!unit.is_empty()).then(|| view! { <small>"\u{a0}" {unit}</small> })}
                </crate::explain::Explain>
            </div>
        </div>
    }
}

#[component]
pub fn Avatar(name: String) -> impl IntoView {
    view! {
        <span class="tcn-avatar tcn-avatar-sm" style=format!("background:{}", avatar_colour(&name))>
            {initials(&name)}
        </span>
    }
}

#[cfg(test)]
mod day_headings {
    use super::*;

    /// "Today" in tests is 16 October 2026 - see [`crate::edit::now`].
    #[test]
    fn the_two_nearest_days_are_named_by_the_calendar() {
        assert_eq!(pretty_day("2026-10-16T00:10:00"), t().expenses.today);
        assert_eq!(pretty_day("2026-10-15T23:50:00"), t().expenses.yesterday);
        assert_eq!(pretty_day("2026-10-14"), format!("14 {} 2026", t().expenses.months[9]));
        assert_eq!(pretty_day("2026-10-17"), format!("17 {} 2026", t().expenses.months[9]));
        assert_eq!(pretty_day("2022-01-05"), format!("5 {} 2022", t().expenses.months[0]));
    }
}

#[cfg(test)]
mod what_went_wrong {
    use super::said_of;
    use crate::api::Trouble;

    /// Each kind says something a reader can act on, and no two say the same thing.
    #[test]
    fn every_kind_of_trouble_says_its_own_thing() {
        let said = [
            said_of(Trouble::Unreachable),
            said_of(Trouble::Answered(404)),
            said_of(Trouble::Answered(409)),
            said_of(Trouble::Answered(500)),
            said_of(Trouble::Answered(418)),
            said_of(Trouble::Ours),
        ];
        let mut sorted = said.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), said.len(), "no two read alike: {said:?}");

        assert!(said[0].contains("did not answer"));
        assert!(said[1].contains("not on the server"));
        assert!(said[2].contains("409"));
        assert!(said[3].contains("in trouble"));
        assert!(said[4].contains("refused"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tour() -> Tour {
        Tour::from_json(include_str!("../../../fixtures/zscph2y.tour.json")).expect("fixture")
    }

    fn flagged(archived: bool, settling: bool) -> Tour {
        let mut t = tour();
        tc_core::extras::set(&mut t.extras, tc_core::extras::ARCHIVED, archived.into());
        tc_core::extras::set(&mut t.extras, tc_core::extras::FINALIZING, settling.into());
        t
    }

    /// Archiving is about the list of tours and nothing else. A tour being settled up opens
    /// on the payments whether or not it has been put away - the app checks both flags here
    /// and lands an archived one on the expenses, while its own list still calls the tour
    /// "settling up".
    #[test]
    fn archiving_does_not_decide_which_tab_a_tour_opens_on() {
        assert_eq!(opens_on(&flagged(false, true)), Tab::Balance);
        assert_eq!(opens_on(&flagged(true, true)), Tab::Balance, "archived as well");
        assert_eq!(opens_on(&flagged(true, false)), Tab::People);
        let mut template = tour();
        tc_core::extras::set(&mut template.extras, tc_core::extras::MENU_TEMPLATE, true.into());
        assert_eq!(opens_on(&template), Tab::Menu, "a menu template is its catalogue");
        assert_eq!(opens_on(&flagged(false, false)), Tab::People);
    }

    /// The app's chip row reads "бухать/вино … Гнездо/ещё … Треш и угар". A byte-order sort
    /// puts every capital before every small letter and answers "Гнездо, Треш, бухать",
    /// which is the list the reader saw side by side with the app's and asked about.
    #[test]
    fn the_categories_are_in_the_order_the_app_offers_them() {
        let cats = categories_in_order(&tour().spendings);
        let folded: Vec<String> = cats.iter().map(|c| c.to_lowercase()).collect();
        let mut wanted = folded.clone();
        wanted.sort();
        assert_eq!(folded, wanted, "ignoring case, the chips are in order: {cats:?}");
        assert!(
            cats.iter().all(|c| !c.trim().is_empty()),
            "an expense with no category is not a chip"
        );
    }

    /// Expenses entered through the new form all carry the same midnight stamp, so the
    /// sort decides nothing between them and what is left is the order the tour stores
    /// them in. The app keeps it - its `OrderByDescending` is stable - and so must this, or
    /// the same day reads one way here and the other way there.
    #[test]
    fn expenses_sharing_a_stamp_stay_in_the_order_the_tour_keeps_them() {
        let t = tour();
        // What the form writes: a day and no time, three in a row on the same one.
        let mut rows: Vec<Spending> = t.spendings.iter().take(3).cloned().collect();
        for s in rows.iter_mut() {
            s.extras.0.insert(
                crate::edit::SPENDING_DATE.to_owned(),
                serde_json::Value::String("2026-09-11".to_owned()),
            );
        }
        let stored: Vec<String> = rows.iter().map(|s| s.id.as_str().to_owned()).collect();

        for newest_first in [true, false] {
            let mut mine = rows.clone();
            order_rows(&mut mine, false, newest_first, &t);
            let shown: Vec<String> = mine.iter().map(|s| s.id.as_str().to_owned()).collect();
            assert_eq!(shown, stored, "newest_first = {newest_first}");
        }
    }

    /// And the days themselves do turn round.
    #[test]
    fn which_way_up_the_list_is_is_still_the_readers_choice() {
        let t = tour();
        let mut newest = t.spendings.clone();
        order_rows(&mut newest, false, true, &t);
        let mut oldest = t.spendings.clone();
        order_rows(&mut oldest, false, false, &t);
        assert!(
            newest.first().unwrap().when() >= oldest.first().unwrap().when(),
            "the two orders do not start on the same end"
        );
        assert_ne!(
            newest.first().unwrap().when(),
            newest.last().unwrap().when(),
            "the fixture spans more than one day, or this test proves nothing"
        );
    }
}
