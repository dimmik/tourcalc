//! Changing tours.
//!
//! The client sends the whole tour back, which is how the app has always saved: the API has
//! no "add a spending" call any more (those routes are commented out in the C# controller),
//! only a PATCH of everything. It works because a tour is small and because the client is
//! the one that edits it.
//!
//! Two rules make that safe enough, and both are inherited rather than invented:
//!
//! * **the soft lock.** Every stored tour carries a `StateGUID`. A save must present the
//!   one it read, or it is refused with 409 - somebody else has written in the meantime and
//!   the loser would silently erase their work.
//! * **the body is not trusted for anything about access.** The id comes from the URL and
//!   the access code from the stored record, so a save cannot move a tour into somebody
//!   else's pile.

use super::{ApiError, Bearer};
use crate::fields;
use crate::state::{AppState, Shared};
use axum::extract::{Path, State};
use axum::Json;
use tc_core::{Tour, TourId};

/// `PATCH /api/Tour/{id}` - store the tour as given, and answer with its id.
///
/// Two different operations arrive here, as they do in the C#. Sending a tour saves it, and
/// sending a *version* of it restores that version - which is why the version check comes
/// first and skips the soft lock: a restore is deliberately overwriting whatever is there.
pub async fn update(
    State(state): State<Shared>,
    Bearer(auth): Bearer,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<String, ApiError> {
    let tour_id = TourId::new(id.clone());
    let stored = state
        .store
        .get(&tour_id)
        .await
        .filter(|t| auth.may_see(&fields::access_code(t)))
        .ok_or_else(|| ApiError::NotFound(format!("no tour with id {id}")))?;

    let mut incoming = Tour::from_json(&body.to_string())
        .map_err(|e| ApiError::BadRequest(format!("could not read the tour: {e}")))?;

    // A version's own record may not be written to: it is what was, and editing it would
    // make it a record of nothing.
    if fields::is_version(&stored) && !state.version_editable {
        return Err(ApiError::Forbidden("Versions are not editable".into()));
    }

    let restoring = fields::is_version(&incoming)
        && incoming.id.as_str() != stored.id.as_str()
        && !fields::is_version(&stored);

    if restoring {
        // The restored copy becomes the tour again, and the state it replaces is kept with
        // a line saying what happened - otherwise a restore is the one change in a tour's
        // history that leaves no trace of what it undid.
        let when = fields::str_of(&incoming, fields::VERSIONED_AT);
        fields::set(&mut incoming, fields::IS_VERSION, false.into());
        fields::set(
            &mut incoming,
            fields::INTERNAL_VERSION_COMMENT,
            format!("Tour Restored to {when}").into(),
        );
    } else {
        let sent_state = fields::str_of(&incoming, fields::STATE);
        let stored_state = fields::str_of(&stored, fields::STATE);
        if stored_state != sent_state {
            return Err(ApiError::Conflict(format!(
                "You are trying to override newer version of tour ({stored_state})"
            )));
        }
        // Whether a record is somebody's history is the store's to say, never the body's.
        // A live tour sent back with `IsVersion: true` - a client's mistake, an imported
        // JSON - used to be written as given: it dropped out of the list and every later
        // save was refused as "not editable", with no way back short of the database.
        //
        // And the other way round: with `TourVersionEditable` on, a version may be written
        // to, but it stays a version of the same tour. Otherwise a body saying
        // `IsVersion: false` turned somebody's history into a tour of its own.
        if fields::is_version(&stored) {
            fields::set(&mut incoming, fields::IS_VERSION, true.into());
            fields::set(
                &mut incoming,
                fields::VERSION_FOR,
                fields::str_of(&stored, fields::VERSION_FOR).into(),
            );
        } else {
            fields::set(&mut incoming, fields::IS_VERSION, false.into());
            fields::remove(&mut incoming, fields::VERSION_FOR);
        }
    }

    // The id and the access code come from what is stored, never from the body.
    incoming.id = tour_id.clone();
    fields::set(&mut incoming, fields::STATE, new_state_guid().into());
    fields::set(
        &mut incoming,
        fields::ACCESS_CODE,
        fields::access_code(&stored).into(),
    );
    // Asked for by whoever is saving, and never stored on the tour itself.
    let asked_comment = fields::str_of(&incoming, fields::INTERNAL_VERSION_COMMENT);
    fields::remove(&mut incoming, fields::INTERNAL_VERSION_COMMENT);

    // What this save did, in words. One decision, used for three things: whether to keep a
    // version at all, what to write on it, and what to tell the people subscribed.
    let change = if asked_comment.is_empty() {
        crate::versions::describe_change(&stored, &incoming)
    } else {
        Some(asked_comment.clone())
    };
    // The menu is written on the version too, so that a changed dinner can be found and
    // undone - but it is not told: a tick on the shopping list is nobody's notification.
    let menu = asked_comment
        .is_empty()
        .then(|| crate::versions::describe_menu(&stored, &incoming))
        .flatten();
    let line = match (&change, menu) {
        (Some(money), Some(menu)) => Some(format!("{money}; {menu}")),
        (money, menu) => money.clone().or(menu),
    };

    // A save that changed only the menu: no version for the shopping, none at all unless the
    // menu's versions are switched on, and one for a whole sitting of planning - see
    // `menu_version`.
    let line = match (&change, &line) {
        (None, Some(_)) if asked_comment.is_empty() => {
            menu_version(&state, &tour_id, &stored, &incoming, line).await
        }
        _ => line,
    };

    let keep_versions = state.versioning;
    let comment_for_version = line;
    let make_version = |previous: &Tour| -> Option<Tour> {
        if !keep_versions {
            return None;
        }
        // A save that changed nothing anybody can name leaves no version. Without that,
        // every reopened tour and every re-saved form would add a line to the history.
        Some(version_of(previous, comment_for_version.clone()?))
    };

    // The check and the write are one step; see `TourStore::replace`.
    match state
        .store
        .replace(
            &tour_id,
            &fields::str_of(&stored, fields::STATE),
            incoming.clone(),
            &make_version,
        )
        .await
    {
        Ok(()) => {
            if let Some(what) = change {
                // Words for a phone rather than the history's line - unless whoever saved
                // asked for a comment (a restore), which says it better than a diff could.
                let told = asked_comment
                    .is_empty()
                    .then(|| crate::news::describe(&stored, &incoming))
                    .flatten();
                state.announce(
                    &id,
                    told.unwrap_or_else(|| format!("{} : {what}", incoming.name)),
                );
            }
            Ok(id)
        }
        Err(crate::store::Refused::NotWritten(why)) => Err(ApiError::NotWritten(format!(
            "The tour was not saved, please try again ({why})"
        ))),
        Err(crate::store::Refused::Stale(now)) => Err(ApiError::Conflict(format!(
            "You are trying to override newer version of tour ({now})"
        ))),
    }
}

/// How long a sitting of menu edits is: the saves within it after the first keep no version
/// of their own.
const MENU_SITTING_SECONDS: u64 = 10 * 60;

/// What a menu-only save writes on its version, or `None` for no version.
///
/// Every save keeps a whole copy of the tour, and the menu is saved a select at a time:
/// planning a week is a hundred saves, the shopping a couple of hundred more. So the
/// shopping keeps none, and planning keeps one per sitting - the state before it, with a
/// line saying more followed - when the tour's newest version is a menu one from the last
/// ten minutes. Restoring that version undoes the sitting, which is what anybody would
/// restore it for.
async fn menu_version(state: &AppState, tour: &TourId, old: &Tour, new: &Tour, line: Option<String>) -> Option<String> {
    // One save giving many products another buyer - "All to Sergey" - is not a tick: it is
    // the shopping of a whole place or trip rewritten at once, and needs a way back. Always
    // a version of its own, whatever the settings, never folded into a sitting. 12.11.2026
    // one such pick took the whole trip's shopping away from two people, and there was no
    // version to restore.
    if crate::versions::buyers_changed(old, new) >= MANY_BUYERS {
        return line;
    }
    if !state.menu_versioning || crate::versions::shopping_only(old, new) {
        return None;
    }
    let (newest, _) = state.store.versions(tour, 0, 1).await;
    if let Some(last) = newest.first() {
        let said = fields::str_of(last, fields::VERSION_COMMENT);
        let recent = fields::str_of(last, fields::VERSIONED_AT) >= fields::stamp_ago(MENU_SITTING_SECONDS);
        if said.starts_with("Menu") && recent {
            if !said.ends_with(MORE) {
                state.store.recomment(&last.id, &format!("{said}{MORE}")).await;
            }
            return None;
        }
    }
    line
}

/// From how many products given another buyer in one save that save keeps a version.
const MANY_BUYERS: usize = 3;

/// Added to a menu version's line when later edits of the same sitting were folded into it.
const MORE: &str = "; and more";

/// The copy of a state that is kept when it is replaced.
pub fn version_of(previous: &Tour, comment: String) -> Tour {
    let mut version = previous.clone();
    // Its own record, pointing at the tour it belongs to.
    version.id = TourId::new(new_version_id());
    fields::set(&mut version, fields::IS_VERSION, true.into());
    fields::set(
        &mut version,
        fields::VERSION_FOR,
        previous.id.as_str().into(),
    );
    fields::set(
        &mut version,
        fields::VERSIONED_AT,
        fields::now_stamp().into(),
    );
    fields::set(&mut version, fields::VERSION_COMMENT, comment.into());
    version
}

/// `POST /api/Tour/add/{accessCode}` - create a tour and answer with its new id.
pub async fn add(
    state: State<Shared>,
    auth: Bearer,
    Path(code): Path<String>,
    body: Json<serde_json::Value>,
) -> Result<String, ApiError> {
    add_under(state, auth, code, None, body).await
}

/// `POST /api/Tour/add/{md5}/md5` - the same, with the code already hashed.
///
/// What an administrator's client has at hand when it clones a tour or restores a version:
/// the tour's own `AccessCodeMD5`, not the code it was made from. Hashing that again filed
/// the copy under md5(md5), where nobody would ever find it.
pub async fn add_md5(
    state: State<Shared>,
    auth: Bearer,
    Path((code, _)): Path<(String, String)>,
    body: Json<serde_json::Value>,
) -> Result<String, ApiError> {
    add_under(state, auth, code, Some(()), body).await
}

async fn add_under(
    State(state): State<Shared>,
    Bearer(auth): Bearer,
    code: String,
    already_md5: Option<()>,
    Json(body): Json<serde_json::Value>,
) -> Result<String, ApiError> {
    // An administrator may open a new pile; everybody else may only add to one that already
    // has something in it. Otherwise a stray code would quietly become a new account.
    if !auth.is_master {
        let mine = state
            .store
            .count(auth.codes_to_search().as_deref(), &|t: &Tour| {
                auth.may_see(&fields::access_code(t))
            })
            .await;
        if mine == 0 {
            return Err(ApiError::Forbidden(
                "Only admin can create first tour for a code".into(),
            ));
        }
        // A limit on how many tours one code may hold, off by default. An administrator is
        // not subject to it, which is the point of asking one.
        let most = state.max_tours_per_code;
        if most >= 0 && mine as i64 >= most {
            return Err(ApiError::Forbidden(format!(
                "You can create up to {most} tours per code. To add more please ask administrator"
            )));
        }
    }

    let target_code = if auth.is_master {
        // The code names the pile the tour goes into, so an administrator has to name one.
        // The client used to send "-" when it had none at hand, and the tour went into the
        // pile of md5("-") - created, and at once invisible to everybody who looked for it.
        let code = code.trim();
        if code.is_empty() || code == "-" {
            return Err(ApiError::BadRequest(
                "Which access code should the tour be filed under?".into(),
            ));
        }
        if already_md5.is_some() {
            code.to_uppercase()
        } else {
            crate::auth::code_md5(code)
        }
    } else {
        // One of the caller's own codes: the one asked for, if the caller holds it - a token
        // carries every code its holder has, and a template saved, or a tour copied, from a
        // tour under the second of them belongs under the second, not the first. Any other
        // code is not the caller's to file under, and the first of theirs is used, as always.
        let asked = if already_md5.is_some() {
            code.trim().to_uppercase()
        } else {
            crate::auth::code_md5(code.trim())
        };
        let mine: Vec<&str> = auth.access_codes().collect();
        mine.iter()
            .find(|c| c.eq_ignore_ascii_case(&asked))
            .or(mine.first())
            .ok_or_else(|| {
                ApiError::Forbidden("No valid access code associated with this token".into())
            })?
            .to_string()
    };

    let mut tour = Tour::from_json(&body.to_string())
        .map_err(|e| ApiError::BadRequest(format!("could not read the tour: {e}")))?;

    let id = new_tour_id();
    tour.id = TourId::new(id.clone());
    fields::set(&mut tour, fields::ACCESS_CODE, target_code.into());
    fields::set(&mut tour, fields::STATE, new_state_guid().into());
    fields::set(&mut tour, fields::CREATED_AT, fields::now_stamp().into());
    // Nobody creates a tour that is already somebody's history.
    fields::remove(&mut tour, fields::IS_VERSION);
    fields::remove(&mut tour, fields::VERSION_FOR);

    if !state.store.store(tour).await {
        return Err(ApiError::NotWritten("The tour was not saved, please try again".into()));
    }
    Ok(id)
}

/// `DELETE /api/Tour/{id}` - remove a tour and answer with its id.
pub async fn delete(
    State(state): State<Shared>,
    Bearer(auth): Bearer,
    Path(id): Path<String>,
) -> Result<String, ApiError> {
    // The last tour under a code is kept: deleting it would leave the code with nothing,
    // and then only an administrator could ever put something back.
    if !auth.is_master {
        let mine = state
            .store
            .count(auth.codes_to_search().as_deref(), &|t: &Tour| {
                auth.may_see(&fields::access_code(t))
            })
            .await;
        if mine <= 1 {
            return Err(ApiError::Forbidden(
                "Only admin can delete last tour for a code".into(),
            ));
        }
    }

    let tour_id = TourId::new(id.clone());
    state
        .store
        .get(&tour_id)
        .await
        .filter(|t| auth.may_see(&fields::access_code(t)))
        .ok_or_else(|| ApiError::NotFound(format!("no tour with id {id}")))?;

    // The versions go with it: they are that tour's history and belong to nobody else.
    let (versions, _) = state.store.versions(&tour_id, 0, usize::MAX).await;
    for v in versions {
        state.store.remove(&v.id).await;
    }
    state.store.remove(&tour_id).await;
    Ok(id)
}

// --- ids, in the shapes the C# writes -----------------------------------------------------

/// The soft lock's value: a timestamp and a random part, in the shape the C# writes.
///
/// Nothing parses it - the only thing anybody does with it is compare it for equality - but
/// keeping the shape means a tour saved here is indistinguishable from one saved there.
pub fn new_state_guid() -> String {
    let now = crate::clock::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        // The C# writes it in UTC+3, and a timestamp that reads differently would look like
        // a bug to anybody comparing two records.
        + 3 * 3600;
    format!("{} .{}", super::stamp(now), random_hex(32))
}

/// The id a suggested payment would have if it were stored.
///
/// The C# gives every generated payment an id that is the MD5 of who pays, the description,
/// the amount and who is paid - so it is the same id every time the settlement is worked out
/// from the same tour. That is what lets a page show a payment, and a form post afterwards
/// name the very same one, without either of them being stored in between.
pub fn transfer_id(t: &tc_core::Transfer) -> String {
    crate::auth::code_md5(&format!(
        "{}{}{}{}",
        t.from.as_str(),
        t.description,
        t.amount.0,
        t.to.as_str()
    ))
}

/// A short id for something new inside a tour, in the style of the existing ones.
pub fn new_spending_id() -> String {
    new_tour_id()
}

/// A version's own id. The C# uses a GUID here, and nothing reads it but the store.
fn new_version_id() -> String {
    format!(
        "{}-{}-{}-{}-{}",
        random_hex(8),
        random_hex(4),
        random_hex(4),
        random_hex(4),
        random_hex(12)
    )
}

/// A short, URL-safe id for a new tour, in the style of the existing ones.
fn new_tour_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    random_bytes(7)
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

fn random_hex(chars: usize) -> String {
    random_bytes(chars.div_ceil(2))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        .chars()
        .take(chars)
        .collect()
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    use p256::elliptic_curve::rand_core::RngCore;
    let mut buf = vec![0u8; n];
    // The same source the signing key uses; no extra dependency for a handful of bytes.
    p256::elliptic_curve::rand_core::OsRng.fill_bytes(&mut buf);
    buf
}
