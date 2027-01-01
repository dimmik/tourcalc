//! Who spent what, who owes whom.
//!
//! **This is the file to read if you want to see what ownership is for.**
//!
//! The C# calculator starts like this:
//!
//! ```csharp
//! public TourCalculator(Tour tour, Currency currency) {
//!     // clone
//!     CurrentTour = JsonConvert.DeserializeObject<Tour>(JsonConvert.SerializeObject(tour));
//! ```
//!
//! The whole tour is serialised to a JSON string and parsed back, purely to obtain a copy
//! nobody else holds - because the calculator then mutates it, and mutating the caller's
//! tour would be a disaster. The copy is not an optimisation; it is a fence.
//!
//! Here the fence is the signature. `calculate` takes `&Tour` - a shared borrow, which
//! cannot be mutated through, and the compiler enforces that rather than trusting us. So
//! there is nothing to protect the caller from, and the copy disappears: not optimised
//! away, simply never needed.
//!
//! The same idea decides the return type. Instead of handing back a mutated tour, we
//! return a separate `Balances` that the caller owns outright. Input borrowed, output
//! owned - "who is allowed to change this" is answered by the types, once, at the border.

use crate::domain::{Kind, Person, Spending, Split, Tour};
use crate::ids::{PersonId, SpendingId};
use crate::money::Cents;

/// Fixed-point scale used while dividing a spending between people.
///
/// Shares are divided in whole units scaled up by this, and rounded down at the very end,
/// so that rounding happens once per person instead of once per spending. The C# code uses
/// the same constant (`_magnitude_`); the arithmetic below is deliberately identical to it,
/// because the two implementations have to agree to the cent.
const MAGNITUDE: i128 = 10_000_000;

/// Below this, in cents, a debt is not worth mentioning - unless the reader says otherwise.
///
/// Half a unit of currency: the difference between "settled" and "owes 0.31" is noise the
/// arithmetic produced, not money anybody is going to hand over. The interface hides amounts
/// under it and the settlement stops chasing them.
///
/// It is the *default*, not the rule. The app lets a reader raise it - somebody settling a
/// month in one currency does not care about the last five units either - so everything that
/// filters by it takes the figure as an argument, and this is what they pass when nobody has
/// said anything.
pub const MINIMUM_MEANINGFUL: i64 = 49;

/// What one person ended up with.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonBalance {
    pub person: PersonId,
    /// What they paid out.
    pub spent: Cents,
    /// What was spent on them.
    pub received: Cents,
}

impl PersonBalance {
    /// Positive - owes money; negative - is owed money.
    pub fn debt(&self) -> Cents {
        self.received - self.spent
    }
}

/// The result of a calculation: owned by the caller, unrelated to the tour it came from.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Balances {
    pub per_person: Vec<PersonBalance>,
}

impl Balances {
    pub fn get(&self, id: &PersonId) -> Option<&PersonBalance> {
        self.per_person.iter().find(|b| &b.person == id)
    }

    /// Everyone who is owed money, deepest credit first.
    ///
    /// Returns an iterator that borrows `self`. The `+ '_` is the compiler asking us to
    /// promise the iterator will not outlive the `Balances` it walks over - which is the
    /// entire content of lifetimes in a codebase like this one.
    pub fn creditors(&self) -> impl Iterator<Item = &PersonBalance> + '_ {
        let mut v: Vec<&PersonBalance> =
            self.per_person.iter().filter(|b| b.debt().0 < 0).collect();
        v.sort_by_key(|b| b.debt().0);
        v.into_iter()
    }

    /// Everyone who owes, largest debt first.
    pub fn debtors(&self) -> impl Iterator<Item = &PersonBalance> + '_ {
        let mut v: Vec<&PersonBalance> =
            self.per_person.iter().filter(|b| b.debt().0 > 0).collect();
        v.sort_by_key(|b| -b.debt().0);
        v.into_iter()
    }

    pub fn total_abs_debt(&self) -> Cents {
        self.per_person.iter().map(|b| b.debt().abs()).sum()
    }
}

/// Whether planned transfers take part in the sums.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub with_planned: bool,
}

/// Whether this is somebody's expense, as opposed to money moving between two people.
///
/// A payback and a transfer inside a family are stored as spendings - they are how the app
/// records "Паша gave Валя 47 026" - but they buy nothing and belong in no total: counting
/// them would say a trip cost more the more often people settled up on the way. They are
/// told apart by having no category, which is what the app has always done and what the
/// screens inside a tour do.
///
/// Drafts that are not counted, and the payments the settlement proposes, are out as well.
pub fn is_an_expense(spending: &Spending) -> bool {
    spending.kind.counts(false) && !spending.description_of_a_payback()
}

/// What a tour cost: every expense, in the currency the tour is read in.
///
/// The one figure the tour screen shows at the top, and the one the list should show beside
/// the tour's name - they used to be worked out in two different places and disagreed, the
/// list adding the paybacks in because it was summing what each person had paid out.
pub fn spent_on_expenses(tour: &Tour) -> Cents {
    tour.spendings
        .iter()
        .filter(|s| is_an_expense(s))
        .map(|s| tour.amount_in_current(s))
        .sum()
}

/// Adds up a tour.
///
/// Borrows the tour and owns nothing of it; returns a fresh `Balances`.
pub fn calculate(tour: &Tour, opts: Options) -> Balances {
    // `counted` borrows from `tour` - it is a list of references, not of copies. No
    // spending is duplicated anywhere in this function.
    let counted: Vec<&Spending> = tour
        .spendings
        .iter()
        .filter(|s| s.kind.counts(opts.with_planned))
        .collect();

    calculate_over(tour, &counted)
}

/// The calculation proper, over an explicit list of spendings to count.
///
/// Split out from `calculate` because the settlement below has to add payments as it goes
/// and recompute over tour spendings *plus* its own - and it does that without copying the
/// tour, by passing a list of references that points into both. That the two lists have
/// different owners is invisible here: a `&Spending` is a `&Spending` whoever holds the
/// value it points at, as long as it outlives this call - which is what the borrow checker
/// verifies at the call site.
fn calculate_over(tour: &Tour, counted: &[&Spending]) -> Balances {
    if tour.persons.is_empty() {
        return Balances::default();
    }

    let total_weight = tour.total_weight();

    let mut per_person: Vec<PersonBalance> = tour
        .persons
        .iter()
        .map(|p| PersonBalance {
            person: p.id.clone(),
            spent: spent_by(p, tour, counted),
            received: received_by(p, tour, counted, total_weight),
        })
        .collect();

    settle_rounding(&mut per_person);

    Balances { per_person }
}

/// The sum of what this person paid for.
fn spent_by(person: &Person, tour: &Tour, counted: &[&Spending]) -> Cents {
    counted
        .iter()
        .filter(|s| s.from == person.id)
        .map(|s| tour.amount_in_current(s))
        .sum()
}

/// The sum of what was spent on this person.
///
/// Each spending's share is computed scaled up by `MAGNITUDE` and rounded once, which is
/// what keeps a tour's shares adding back up to the amounts that were actually paid.
fn received_by(person: &Person, tour: &Tour, counted: &[&Spending], total_weight: i64) -> Cents {
    let scaled_total: i128 = counted
        .iter()
        .filter_map(|s| share_of(s, person, tour, total_weight))
        .sum();

    Cents(((scaled_total + MAGNITUDE / 2) / MAGNITUDE) as i64)
}

/// This person's share of one spending, scaled by [`MAGNITUDE`], or `None` if it was not
/// for them.
///
/// Split out so that the totals and the breakdown behind them cannot drift apart: there is
/// one place that decides what a share is.
fn share_of(s: &Spending, person: &Person, tour: &Tour, total_weight: i64) -> Option<i128> {
    let amount = tour.amount_in_current(s).0 as i128;

    // Three arms, and the compiler will not let a fourth appear unnoticed: adding a
    // variant to `Split` breaks this match until it is handled.
    match &s.split {
        Split::Everyone => Some(amount * person.weight as i128 * MAGNITUDE / total_weight as i128),

        Split::ByWeight(to) if to.contains(&person.id) => {
            let group_weight: i64 = to
                .iter()
                .filter_map(|id| tour.person(id))
                .map(|p| p.weight as i64)
                .sum();
            let group_weight = if group_weight == 0 { 1 } else { group_weight };
            Some(amount * person.weight as i128 * MAGNITUDE / group_weight as i128)
        }

        Split::Equally(to) if to.contains(&person.id) => {
            Some(amount * MAGNITUDE / to.len().max(1) as i128)
        }

        // Not one of theirs.
        _ => None,
    }
}

/// One person's share of one spending, in the tour's current currency - `None` when it was
/// not for them.
///
/// The same arithmetic the balances use ([`share_of`]), rounded on its own. For a screen
/// that says who an expense was for and how much of it each of them carries: an equal
/// split is equal, whatever the weights, and a figure worked out here any other way would
/// disagree with the balance it is meant to explain.
pub fn share(tour: &Tour, spending: &Spending, person: &PersonId) -> Option<Cents> {
    let who = tour.person(person)?;
    let scaled = share_of(spending, who, tour, tour.total_weight())?;
    Some(Cents(((scaled + MAGNITUDE / 2) / MAGNITUDE) as i64))
}

/// Nudges one person so that what is owed equals what is due.
///
/// Dividing in whole cents leaves a remainder: the sum of everybody's credit need not equal
/// the sum of everybody's debt, and a settlement built on that would never converge. The
/// C# code does the same thing in `DealWithRoundErrors`, and the choice of who absorbs the
/// remainder is reproduced exactly - first anyone the difference would bring to zero, then
/// the largest creditor or the largest debtor, whichever is larger.
fn settle_rounding(per_person: &mut [PersonBalance]) {
    let credit: i64 = per_person
        .iter()
        .map(|b| b.debt().0)
        .filter(|d| *d < 0)
        .sum::<i64>();
    let debit: i64 = per_person
        .iter()
        .map(|b| b.debt().0)
        .filter(|d| *d > 0)
        .sum::<i64>();
    let diff = -credit - debit;
    if diff == 0 {
        return;
    }

    // `iter().position(...)` finds an index rather than a reference: taking a shared borrow
    // and then mutating through it is precisely what the borrow checker forbids, so we look
    // first and mutate second.
    let target = per_person
        .iter()
        .position(|b| b.debt().0 + diff == 0)
        .or_else(|| {
            let max_credit = per_person.iter().map(|b| -b.debt().0).max().unwrap_or(0);
            let max_debit = per_person.iter().map(|b| b.debt().0).max().unwrap_or(0);
            if max_credit > max_debit {
                per_person.iter().position(|b| -b.debt().0 == max_credit)
            } else {
                per_person.iter().position(|b| b.debt().0 == max_debit)
            }
        });

    if let Some(i) = target {
        per_person[i].received += Cents(diff);
    }
}

/// One suggested payment from one person to another.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub from: PersonId,
    pub to: PersonId,
    /// The amount as stored - **not** necessarily in the currency the tour is shown in.
    ///
    /// A payment suggested now is made in the tour's current currency, but one already
    /// stored can be in any of the tour's currencies: one of the fixtures carries a planned
    /// payment in RSD on a tour displayed in EUR. Use `Tour::amount_in_current` to show it.
    pub amount: Cents,
    pub currency: crate::domain::Currency,
    /// What the app writes on the row: "Family 'x' -> 'y'" or "X 'x' -> 'y'".
    pub description: String,
}

#[derive(Debug, PartialEq)]
pub enum CalcError {
    /// The settlement loop did not run out of debtors in time. In C# this is a bare
    /// `throw new Exception(...)`; here the caller can see it in the type and decide.
    DidNotConverge { max: usize },
}

impl std::fmt::Display for CalcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CalcError::DidNotConverge { max } => {
                write!(f, "settlement did not converge in {max} iterations")
            }
        }
    }
}

const MAX_ITERATIONS: usize = 500;

/// Works out the payments that square everyone up.
///
/// Three steps, in this order. The first and the last are the C# implementation's, and for a
/// tour without the second they have to agree with it payment for payment:
///
/// 1. **Families.** Anyone paid for by somebody else settles with their payer first, so a
///    family shows up as one payment instead of four.
/// 2. **"Together" first**, where it is ticked. People of one "Together" - a couple with
///    separate budgets - pay each other as far as their balances allow, and only what is
///    left goes to the others. See [`pick_together`].
/// 3. **Cross payments.** Repeatedly take the deepest creditor and the largest debtor and
///    move as much as fits between them. That zeroes at least one of the two, so the
///    problem shrinks every round.
///
/// The subtlety - and the thing an earlier version of this file got wrong - is that each
/// payment is *appended to the spendings and everything recomputed*, rather than subtracted
/// from the balances. It matters because `settle_rounding` runs at the end of every
/// calculation and can hand the odd cent to a different person once the payments are in.
/// Adjusting balances directly gives a settlement that is just as valid and not the same,
/// and "just as valid" is no use to somebody comparing the screen with what it said before.
///
/// A tour that already carries planned payments - one loaded from storage - keeps them:
/// they take part in the sums and come back in the result, exactly as in C#.
pub fn suggest_settlement(tour: &Tour) -> Result<Vec<Transfer>, CalcError> {
    // Owned, and local to this call. `counted` below points into both this and `tour`.
    let mut planned: Vec<Spending> = tour
        .spendings
        .iter()
        .filter(|s| s.kind == Kind::Planned)
        .cloned()
        .collect();

    suggest_families(tour, &mut planned);

    for _ in 0..=MAX_ITERATIONS {
        let balances = calculate_over(tour, &with_planned(tour, &planned));

        let Some((creditor, debtor)) =
            pick_together(tour, &balances).or_else(|| pick_pair(tour, &balances))
        else {
            return Ok(planned.iter().map(Transfer::of).collect());
        };

        let credit = -creditor.debt();
        let debt = debtor.debt();
        planned.push(payment(
            tour,
            debtor.person.clone(),
            creditor.person.clone(),
            if credit > debt { debt } else { credit },
            "X",
        ));
    }

    Err(CalcError::DidNotConverge {
        max: MAX_ITERATIONS,
    })
}

/// One line of a person's breakdown: a spending, and what it meant for them.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// The spending this came from. `None` for the rounding line, which belongs to no
    /// single spending.
    pub spending: Option<SpendingId>,
    pub description: String,
    /// Who paid for it. Only interesting on the "charged" side.
    pub from: Option<PersonId>,
    pub category: String,
    /// What this person paid, or was charged, in the tour's current currency.
    pub amount: Cents,
}

/// What adds up to a person's two totals.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Breakdown {
    /// Spendings this person paid for, in full.
    pub paid: Vec<Line>,
    /// Their share of each spending that was for them.
    pub charged: Vec<Line>,
}

impl Breakdown {
    pub fn paid_total(&self) -> Cents {
        self.paid.iter().map(|l| l.amount).sum()
    }
    pub fn charged_total(&self) -> Cents {
        self.charged.iter().map(|l| l.amount).sum()
    }
}

/// Where a person's numbers come from, spending by spending.
///
/// The app shows this behind every figure, and it has to add up to the figure exactly -
/// a breakdown whose lines do not sum to the total it explains is worse than none.
///
/// That is harder than it sounds, and the last line is why. Two roundings sit between the
/// individual shares and the total shown above them:
///
/// * a share is divided in whole cents, so the rounded shares of one spending need not add
///   up to that spending, nor a person's rounded shares to their rounded total;
/// * [`settle_rounding`] then moves the tour's whole remainder onto a single person, so
///   *that* person's total is deliberately a few cents away from their own arithmetic.
///
/// Rather than paper over either, both land in one final line. The C# does the same and
/// calls it "Distribution Rounding Error"; this uses a plainer name for the same cents.
/// The total is taken from [`calculate`] and not recomputed here, so the figure explained
/// is by construction the figure displayed.
pub fn breakdown(tour: &Tour, person: &PersonId, opts: Options) -> Breakdown {
    let Some(who) = tour.person(person) else {
        return Breakdown::default();
    };

    let counted: Vec<&Spending> = tour
        .spendings
        .iter()
        .filter(|s| s.kind.counts(opts.with_planned))
        .collect();

    let paid: Vec<Line> = counted
        .iter()
        .filter(|s| &s.from == person)
        .map(|s| Line {
            spending: Some(s.id.clone()),
            description: describe(s),
            from: None,
            category: s.category.clone(),
            amount: tour.amount_in_current(s),
        })
        .collect();

    let total_weight = tour.total_weight();
    let mut charged: Vec<Line> = Vec::new();

    for s in &counted {
        let Some(share) = share_of(s, who, tour, total_weight) else {
            continue;
        };
        charged.push(Line {
            spending: Some(s.id.clone()),
            description: describe(s),
            from: Some(s.from.clone()),
            category: s.category.clone(),
            // Rounded per spending, which is what the reader sees against each line.
            amount: Cents(((share + MAGNITUDE / 2) / MAGNITUDE) as i64),
        });
    }

    // The authority on the total is whatever the balances say - including the remainder
    // this person may have absorbed for the whole tour.
    let rounded_total = calculate(tour, opts)
        .get(person)
        .map(|b| b.received)
        .unwrap_or_default();
    let lines_total: Cents = charged.iter().map(|l| l.amount).sum();
    let drift = rounded_total - lines_total;
    if !drift.is_zero() {
        charged.push(Line {
            spending: None,
            description: "rounding the shares".to_owned(),
            from: None,
            category: String::new(),
            amount: drift,
        });
    }

    Breakdown { paid, charged }
}

fn describe(s: &Spending) -> String {
    if s.description.trim().is_empty() {
        "no description".to_owned()
    } else {
        s.description.clone()
    }
}

/// What the balances list shows: how much each person still has to hand over, or is still
/// owed, once the suggested payments are made.
///
/// Not the raw balance from [`calculate`], and the difference is deliberate. Somebody who
/// is paid for by another does not appear at all - their share has been rolled into whoever
/// pays for them - and what is shown for everybody else is the net of the payments
/// *between* people rather than their standing with the tour. That is why a payer whose
/// children owe him reads "owes 38 457" and not the smaller figure left after they settle
/// with him.
///
/// `transfers` is the settlement with the family payments taken out: those are shown
/// separately and must not net off here.
pub fn settlement_summary(
    tour: &Tour,
    transfers: &[Transfer],
    // What is too small to be worth a line. `MINIMUM_MEANINGFUL` unless a reader has
    // changed it.
    ignore_below: Cents,
) -> Vec<(PersonId, Cents)> {
    let mut rows: Vec<(PersonId, Cents)> = tour
        .persons
        .iter()
        // Only people who settle up themselves: whoever is paid for by somebody else is
        // shown inside that person's family, not as a line of their own.
        .filter(|p| p.parent.is_none())
        // The same threshold the rows are then judged by. With zero here a single cent of
        // rounding decided the *side* - and a person owed thousands came out as a payer of
        // one cent, which the filter below then dropped from the list entirely.
        .map(|p| (p.id.clone(), will_pay(tour, transfers, &p.id, ignore_below)))
        .filter(|(_, amount)| amount.abs() > ignore_below)
        .collect();

    rows.sort_by_key(|(_, amount)| -amount.0);
    rows
}

/// The payments one person actually makes or receives when the tour is settled.
///
/// Answers two things at once, because they are one decision: whether this person is paying
/// or collecting, and which payments say so. The rule is the app's, and it is not the
/// obvious one - it does not net what somebody pays against what they receive. It asks
/// **"has this person anything to pay?"**; if they have, those payments are the whole
/// answer and money coming in is not subtracted.
///
/// The difference is the odd cent, and it is not academic. Dividing in whole cents can leave
/// somebody who is plainly owed 5 055 with a two-cent payment to make. Netting calls them a
/// creditor; this rule calls them a payer, because the question it asks is "anything to
/// pay?" and two cents is an answer of yes.
///
/// `ignore_below` is what is too small to count, and it decides **both** halves: which
/// payments are listed, and - because the side is chosen from those same payments - whether
/// this person pays or collects at all. That is the whole of the parameter, and getting it
/// wrong is how a tour ends up saying two different things at once.
///
/// **Pass the threshold the reader is shown, never zero.** At zero the two-cent payment
/// counts, so somebody who is owed 15 628 is classified as a payer of two cents - which the
/// display then rounds away, and calls them settled, on a screen that lists the 15 628
/// coming to them. The app does exactly that (`AmountAPersonWillPay` in
/// `TCalcCore/Logic/CalcUtilities.cs` passes `0`), and it is the one place this port
/// knowingly departs from it: three of the four people owed money in a real tour were
/// labelled "settled". See `review-2026-09-22.md`, section 0.
///
/// The returned payments are borrowed from `transfers`, which is what the `'a` says: the
/// list may not be dropped while these are still in hand. No copy is made to answer a
/// question about somebody's money.
pub fn settlement_for<'a>(
    tour: &Tour,
    transfers: &'a [Transfer],
    who: &PersonId,
    ignore_below: Cents,
) -> (bool, Vec<&'a Transfer>) {
    // A payment between somebody and whoever pays for them is family business, and is part
    // of neither one's settlement with the group.
    let within_family = |other: &PersonId| -> bool {
        let mine = tour.person(who).and_then(|p| p.parent.clone());
        let theirs = tour.person(other).and_then(|p| p.parent.clone());
        mine.as_ref() == Some(other) || theirs.as_ref() == Some(who)
    };
    let big_enough = |t: &Transfer| tour.convert(t.amount, &t.currency) > ignore_below;

    let outgoing: Vec<&Transfer> = transfers
        .iter()
        .filter(|t| &t.from == who && big_enough(t))
        .collect();

    // The side is chosen before family payments are struck out - so somebody whose only
    // payment is to the person they are settled through comes out at nothing, rather than
    // falling through to the other branch and being reported as a creditor.
    if !outgoing.is_empty() {
        return (
            true,
            outgoing
                .into_iter()
                .filter(|t| !within_family(&t.to))
                .collect(),
        );
    }

    (
        false,
        transfers
            .iter()
            .filter(|t| &t.to == who && big_enough(t) && !within_family(&t.from))
            .collect(),
    )
}

/// What one person hands over, as a single figure: negative if they collect instead.
pub fn will_pay(tour: &Tour, transfers: &[Transfer], who: &PersonId, ignore_below: Cents) -> Cents {
    let (paying, rows) = settlement_for(tour, transfers, who, ignore_below);
    let total: Cents = rows
        .iter()
        .map(|t| tour.convert(t.amount, &t.currency))
        .sum();
    if paying {
        total
    } else {
        -total
    }
}

/// Splits a settlement into the payments inside families and the rest.
///
/// The interface shows them apart: a payment between a child and whoever pays for them is
/// not something the group has to arrange.
pub fn split_family(transfers: &[Transfer]) -> (Vec<&Transfer>, Vec<&Transfer>) {
    transfers
        .iter()
        .partition(|t| t.description.starts_with("Family"))
}

/// The next payment inside a "Together" that settles among itself first, or `None` when no
/// such pair is left: nothing is ticked, or everybody in it is on the same side.
///
/// Off unless ticked. "Together" had only ever been the order of the lists, and among the
/// tours of 2026 it would have changed what five of them propose - two of those to more
/// payments than before.
fn pick_together<'a>(
    tour: &Tour,
    balances: &'a Balances,
) -> Option<(&'a PersonBalance, &'a PersonBalance)> {
    let ticked: Vec<String> = tour
        .persons
        .iter()
        .filter(|p| p.together_first())
        .filter_map(Person::together_key)
        .collect();
    if ticked.is_empty() {
        return None;
    }
    let of = |b: &PersonBalance| {
        tour.person(&b.person)
            .and_then(Person::together_key)
            .filter(|text| ticked.contains(text))
    };
    balances.creditors().find_map(|creditor| {
        let text = of(creditor)?;
        let debtor = balances.debtors().find(|b| of(b).as_ref() == Some(&text))?;
        Some((creditor, debtor))
    })
}

/// Chooses who pays whom next, or `None` when nobody owes anybody.
///
/// Deepest creditor and largest debtor, with two preferences on top - both inherited from
/// the C# implementation, and both of which looked dead until the data proved otherwise:
///
/// * a creditor whose group is marked with a leading "r" is paid back before the others;
/// * a debtor from the creditor's own group is left for last, because people who travel
///   together settle up between themselves anyway.
///
/// The seed data has two people sharing the group "araaa", and that is the whole reason the
/// suggested payments differ if this is left out.
fn pick_pair<'a>(
    tour: &Tour,
    balances: &'a Balances,
) -> Option<(&'a PersonBalance, &'a PersonBalance)> {
    let group_of = |b: &PersonBalance| tour.person(&b.person).and_then(|p| p.group.clone());
    let preferred = |b: &PersonBalance| {
        tour.person(&b.person)
            .is_some_and(Person::is_preferred_creditor)
    };

    let creditors: Vec<&PersonBalance> = balances.creditors().collect();
    let creditor = *creditors
        .iter()
        .find(|b| preferred(b))
        .or_else(|| creditors.first())?;

    let creditor_group = group_of(creditor);
    let debtors: Vec<&PersonBalance> = balances.debtors().collect();
    // Same group only counts when both actually have one: C# hands everyone a fresh random
    // id when the data has none, so two people with no group are never each other's group.
    let outside = |b: &PersonBalance| match (&creditor_group, group_of(b)) {
        (Some(a), Some(c)) => *a != c,
        _ => true,
    };
    let debtor = *debtors
        .iter()
        .find(|b| outside(b))
        .or_else(|| debtors.first())?;

    Some((creditor, debtor))
}

/// The balances as they would stand once the given payments have been made.
///
/// The app needs this to show what is left to settle, and it is also the only honest way to
/// check a settlement: subtracting the payments from the balances by hand is not the same
/// arithmetic, because `settle_rounding` runs at the end of every calculation and can put
/// the odd cent on a different person once the payments are in.
pub fn balances_after(tour: &Tour, transfers: &[Transfer]) -> Balances {
    let payments: Vec<Spending> = transfers
        .iter()
        .map(|t| {
            let mut sp = payment(tour, t.from.clone(), t.to.clone(), t.amount, "X");
            // Keep the transfer's own currency: rebuilding it in the tour's current one
            // would silently revalue a payment stored in another.
            sp.currency = t.currency.clone();
            sp
        })
        .collect();
    calculate_over(tour, &with_planned(tour, &payments))
}

/// Everything that counts, from the tour and from the payments suggested so far.
///
/// The returned references point into two different owners, and neither is copied. Both
/// outlive the borrow, which is all the compiler needs to know.
fn with_planned<'a>(tour: &'a Tour, planned: &'a [Spending]) -> Vec<&'a Spending> {
    tour.spendings
        .iter()
        .filter(|s| s.kind != Kind::Planned && s.kind.counts(false))
        .chain(planned.iter())
        .collect()
}

/// Moves each dependant's balance onto whoever pays for them.
fn suggest_families(tour: &Tour, planned: &mut Vec<Spending>) {
    let balances = calculate_over(tour, &with_planned(tour, planned));

    // Who has a payer, owes or is owed something, and whose payer is actually on the tour.
    let dependants: Vec<&Person> = tour
        .persons
        .iter()
        .filter(|p| p.parent.is_some())
        .filter(|p| {
            balances
                .get(&p.id)
                .map(|b| !b.debt().is_zero())
                .unwrap_or(false)
        })
        .filter(|p| {
            p.parent
                .as_ref()
                .is_some_and(|id| tour.person(id).is_some())
        })
        .collect();

    // Break chains: somebody who is themselves paid for by another dependant is left out,
    // so that a debt is never moved twice.
    let payers_in_list: Vec<&PersonId> = dependants.iter().map(|p| &p.id).collect();
    let dependants: Vec<&Person> = dependants
        .iter()
        .filter(|p| {
            p.parent
                .as_ref()
                .is_some_and(|parent| !payers_in_list.contains(&parent))
        })
        .copied()
        .collect();

    for d in dependants {
        let parent = d.parent.clone().expect("filtered above");
        let debt = balances.get(&d.id).expect("filtered above").debt();
        let name_of = |id: &PersonId| {
            tour.person(id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "n/a".to_owned())
        };
        let description = format!("Family '{}' -> '{}'", name_of(&d.id), name_of(&parent));
        let mut sp = payment(tour, d.id.clone(), parent, debt, "Family");
        sp.description = description;
        planned.push(sp);
    }
}

/// A suggested payment, shaped like the spending the C# calculator appends.
fn payment(tour: &Tour, from: PersonId, to: PersonId, amount: Cents, tag: &str) -> Spending {
    let name_of = |id: &PersonId| {
        tour.person(id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "n/a".to_owned())
    };
    Spending {
        id: SpendingId::new(String::new()),
        description: format!("{tag} '{}' -> '{}'", name_of(&from), name_of(&to)),
        // Empty on purpose: a settling payment is not an expense, and the app leans on the
        // empty category to tell the two apart.
        category: String::new(),
        amount,
        currency: tour.currency().clone(),
        from,
        split: Split::Equally(vec![to]),
        remembered_split: None,
        kind: Kind::Planned,
        extras: Default::default(),
    }
}

impl Transfer {
    fn of(s: &Spending) -> Transfer {
        Transfer {
            from: s.from.clone(),
            to: match &s.split {
                Split::Equally(to) | Split::ByWeight(to) => {
                    to.first().cloned().unwrap_or_else(|| PersonId::new(""))
                }
                Split::Everyone => PersonId::new(""),
            },
            amount: s.amount,
            currency: s.currency.clone(),
            description: s.description.clone(),
        }
    }
}

#[cfg(test)]
mod what_a_tour_cost {
    use super::*;
    use crate::{Kind, Split};

    fn tour() -> Tour {
        Tour::from_json(include_str!("../../../fixtures/hs3huvy.tour.json")).expect("fixture")
    }

    /// A payback is how the app writes down "he gave her the money", not a thing anybody
    /// bought: it must not make the trip look more expensive.
    #[test]
    fn paybacks_are_not_part_of_what_a_tour_cost() {
        let mut t = tour();
        let before = spent_on_expenses(&t);
        assert!(before.0 > 0, "the fixture has expenses");

        let mut payback = t.spendings[0].clone();
        payback.id = crate::SpendingId::new("a-payback");
        payback.description = "X 'Паша' -> 'Валя'".into();
        payback.category = String::new();
        payback.amount = Cents(47_026);
        payback.split = Split::Equally(vec![t.persons[1].id.clone()]);
        t.spendings.push(payback);

        assert_eq!(spent_on_expenses(&t), before, "the total did not move");
        // And what each person paid out - which is what the balances are made of - did.
        let after = calculate(&t, Options::default());
        let paid: i64 = after.per_person.iter().map(|b| b.spent.0).sum();
        assert!(paid > before.0, "a payback is still money leaving somebody's pocket");
    }

    /// The settlement's own proposals are not expenses either.
    #[test]
    fn what_is_only_proposed_is_not_counted() {
        let mut t = tour();
        let before = spent_on_expenses(&t);
        let mut planned = t.spendings[0].clone();
        planned.id = crate::SpendingId::new("proposed");
        planned.kind = Kind::Planned;
        planned.amount = Cents(1_000_000);
        t.spendings.push(planned);
        assert_eq!(spent_on_expenses(&t), before);
    }

    /// The figure is in the currency the tour is being read in, like every other total.
    #[test]
    fn it_is_in_the_currency_on_screen() {
        let t = tour();
        let by_hand: Cents = t
            .spendings
            .iter()
            .filter(|s| is_an_expense(s))
            .map(|s| t.amount_in_current(s))
            .sum();
        assert_eq!(spent_on_expenses(&t), by_hand);
    }
}

#[cfg(test)]
mod which_side_of_the_settlement {
    use super::*;

    fn tour() -> Tour {
        Tour::from_json(include_str!("../../../fixtures/hs3huvy.tour.json")).expect("fixture")
    }

    fn id_of(tour: &Tour, name: &str) -> PersonId {
        tour.persons
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no {name} in the fixture"))
            .id
            .clone()
    }

    /// Dividing in whole cents leaves crumbs. This tour's settlement has five real payments
    /// and six of two cents each, and one of the crumbs is Паша's - who is owed 15 628.
    ///
    /// The crumb must not decide which side he is on. It used to: the side was chosen from
    /// payments above *zero*, so he was a payer of two cents, and two cents then rounded
    /// away into "settled" - on a screen listing the 15 628 coming to him.
    #[test]
    fn a_crumb_does_not_turn_somebody_who_is_owed_money_into_a_payer() {
        let t = tour();
        let all = suggest_settlement(&t).expect("a settlement");
        let threshold = Cents(MINIMUM_MEANINGFUL);
        let pasha = id_of(&t, "Паша");

        let crumb = all
            .iter()
            .any(|x| x.from == pasha && t.convert(x.amount, &x.currency) <= threshold);
        let coming: i64 = all
            .iter()
            .filter(|x| x.to == pasha && t.convert(x.amount, &x.currency) > threshold)
            .map(|x| t.convert(x.amount, &x.currency).0)
            .sum();
        assert!(crumb, "the fixture is the one with the rounding crumbs");
        assert!(coming > 15_000, "and real money comes the other way: {coming}");

        assert_eq!(
            will_pay(&t, &all, &pasha, threshold),
            Cents(-coming),
            "he collects what is coming to him, crumb or no crumb"
        );
    }

    /// The two screens must not contradict each other: whoever is named in a payment worth
    /// showing is named in the summary, on the side the payment puts them.
    #[test]
    fn the_summary_agrees_with_the_payments_it_summarises() {
        let t = tour();
        let all = suggest_settlement(&t).expect("a settlement");
        let threshold = Cents(MINIMUM_MEANINGFUL);
        let summary = settlement_summary(&t, &all, threshold);
        let (_, between) = split_family(&all);

        for payment in between
            .iter()
            .filter(|x| t.convert(x.amount, &x.currency) > threshold)
        {
            for (who, paying) in [(&payment.from, true), (&payment.to, false)] {
                // Somebody paid for by another settles through them and has no line here.
                if t.person(who).is_some_and(|p| p.parent.is_some()) {
                    continue;
                }
                let row = summary.iter().find(|(id, _)| id == who);
                let name = t.person(who).map(|p| p.name.clone()).unwrap_or_default();
                let Some((_, amount)) = row else {
                    panic!("{name} is in a payment of {} but not in the summary", payment.amount.0);
                };
                assert_eq!(
                    amount.0 > 0,
                    paying,
                    "{name} is on the wrong side of the summary"
                );
            }
        }
    }
}

#[cfg(test)]
mod together_first {
    use super::*;
    use crate::extras;

    /// A couple with separate budgets, and two others. As on a real trip: Pavel owes a little
    /// more than Sasha, so by size alone it is Pavel who is sent to Valya, and Sasha to Dima.
    fn tour(ticked: &[&str], paid: &[(&str, i64)]) -> Tour {
        let person = |id: &str, together: &str| {
            let mut p = serde_json::json!({"GUID": id, "Name": id, "Weight": 100});
            if !together.is_empty() {
                p["FamilyId"] = together.into();
            }
            if ticked.contains(&id) {
                p["TogetherFirst"] = true.into();
            }
            p
        };
        let currency = serde_json::json!({"Id": "RSD", "Name": "RSD", "CurrencyRate": 100});
        let spendings: Vec<_> = paid
            .iter()
            .enumerate()
            .map(|(i, (who, amount))| {
                serde_json::json!({
                    "GUID": format!("s{i}"), "Description": "x", "Type": "Common",
                    "AmountInCents": amount, "FromGuid": who, "ToAll": true, "ToGuid": [],
                    "Currency": currency
                })
            })
            .collect();
        let json = serde_json::json!({
            "Id": "t", "Name": "t", "Currencies": [currency], "TourCurrencyId": "RSD",
            "Persons": [
                person("dima", ""), person("sasha", "Ivanovs"),
                person("valya", " Ivanovs "), person("pavel", "")
            ],
            "Spendings": spendings
        });
        Tour::from_json(&json.to_string()).expect("tour")
    }

    /// Shares of 100 000: dima +46 000, valya +84 000, sasha -64 000, pavel -66 000.
    const TRIP: [(&str, i64); 4] =
        [("dima", 146_000), ("valya", 184_000), ("sasha", 36_000), ("pavel", 34_000)];

    fn payments(t: &Tour) -> Vec<(String, String, i64)> {
        suggest_settlement(t)
            .expect("a settlement")
            .iter()
            .map(|x| (x.from.as_str().to_owned(), x.to.as_str().to_owned(), x.amount.0))
            .collect()
    }

    fn pay(from: &str, to: &str, amount: i64) -> (String, String, i64) {
        (from.to_owned(), to.to_owned(), amount)
    }

    /// The text alone is the order of a list, as it always was.
    #[test]
    fn unticked_changes_nothing() {
        assert_eq!(
            payments(&tour(&[], &TRIP)),
            [pay("pavel", "valya", 66_000), pay("sasha", "dima", 46_000), pay("sasha", "valya", 18_000)]
        );
    }

    /// Ticked on either of them, or on both: one answer, and nobody is left owing.
    #[test]
    fn a_couple_pays_each_other_before_the_rest() {
        for ticked in [&["sasha"][..], &["valya"], &["sasha", "valya"]] {
            let t = tour(ticked, &TRIP);
            assert_eq!(
                payments(&t),
                [pay("sasha", "valya", 64_000), pay("pavel", "dima", 46_000), pay("pavel", "valya", 20_000)],
                "{ticked:?}"
            );
            let left = balances_after(&t, &suggest_settlement(&t).unwrap());
            assert_eq!(left.total_abs_debt(), Cents::ZERO);
        }
    }

    /// Both owe, or both are owed: there is nothing to settle between them, and nobody is
    /// made to carry the other's money.
    #[test]
    fn on_the_same_side_they_settle_as_everybody_does() {
        let both_owe = [("dima", 300_000), ("pavel", 100_000)];
        assert_eq!(payments(&tour(&["sasha"], &both_owe)), payments(&tour(&[], &both_owe)));
        let both_owed = [("sasha", 210_000), ("valya", 190_000)];
        assert_eq!(payments(&tour(&["sasha"], &both_owed)), payments(&tour(&[], &both_owed)));
    }

    /// The lists put "Ивановы" and "ивановы" side by side, so they settle as one too.
    #[test]
    fn the_same_text_in_another_case_is_the_same() {
        let mut t = tour(&["sasha"], &TRIP);
        for (id, text) in [("sasha", "Семёновы"), ("valya", "семеновы ")] {
            let p = t.persons.iter_mut().find(|p| p.id.as_str() == id).unwrap();
            extras::set(&mut p.extras, extras::TOGETHER, text.into());
        }
        assert_eq!(payments(&t)[0], pay("sasha", "valya", 64_000));
    }

    /// Ticked with no text, which an edit made elsewhere could leave: nobody is "together"
    /// with everybody else who has none.
    #[test]
    fn a_tick_without_a_text_means_nothing() {
        assert_eq!(payments(&tour(&["dima", "pavel"], &TRIP)), payments(&tour(&[], &TRIP)));
    }

    /// Whoever they pay for still settles through them, before the couple does.
    #[test]
    fn children_go_through_their_parent_first() {
        let mut t = tour(&["valya"], &TRIP);
        let mut kid = t.persons[0].clone();
        kid.id = PersonId::new("kid");
        kid.name = "kid".into();
        kid.parent = Some(PersonId::new("sasha"));
        t.persons.push(kid);
        let all = suggest_settlement(&t).expect("a settlement");
        let (family, between) = split_family(&all);
        assert_eq!(family.len(), 1);
        // 80 000 each now: sasha -44 000 and the kid's -80 000; valya +104 000.
        assert_eq!((between[0].from.as_str(), between[0].to.as_str(), between[0].amount), ("sasha", "valya", Cents(104_000)));
        assert!(balances_after(&t, &all).total_abs_debt() <= Cents(MINIMUM_MEANINGFUL));
    }
}
