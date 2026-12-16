//! The assertion's subject, conditions and session, checked as java-saml's strict mode does:
//! times with [`DRIFT`] seconds of clock drift either way.

use oss_xmldsig::Document;

use super::response::{DRIFT, Expect, SAML, child, children, in_response_to};

const BEARER: &str = "urn:oasis:names:tc:SAML:2.0:cm:bearer";

/// The `AuthnStatement`'s session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    /// `SessionIndex`.
    pub index: Option<String>,
    /// `SessionNotOnOrAfter`, seconds.
    pub end: Option<i64>,
}

/// An `xs:dateTime` as seconds since the epoch.
///
/// # Errors
///
/// The text is not an RFC 3339 time with a zone.
pub fn seconds(text: &str) -> Result<i64, String> {
    text.trim()
        .parse::<jiff::Timestamp>()
        .map(jiff::Timestamp::as_second)
        .map_err(|_| format!("[{text}] is not a dateTime"))
}

fn time(doc: &Document, id: usize, name: &str) -> Result<Option<i64>, String> {
    doc.attr(id, name).map(seconds).transpose()
}

/// Whether `now` is before `not_on_or_after`, with drift.
fn before(now: i64, not_on_or_after: i64) -> bool {
    now < not_on_or_after.saturating_add(DRIFT)
}

/// Whether `now` is at or after `not_before`, with drift.
fn after(now: i64, not_before: i64) -> bool {
    now.saturating_add(DRIFT) >= not_before
}

/// Checks the subject and conditions; answers until when the assertion is usable, for the
/// replay set.
///
/// # Errors
///
/// No `NameID`, no usable bearer confirmation, a time outside its window, or an audience that
/// leaves out the SP.
pub fn check(doc: &Document, assertion: usize, expect: &Expect<'_>) -> Result<i64, String> {
    let subject = child(doc, assertion, SAML, "Subject")
        .ok_or_else(|| "the assertion has no Subject".to_owned())?;
    if child(doc, subject, SAML, "NameID").is_none() {
        return Err("the subject has no NameID".to_owned());
    }
    let mut usable_until = bearer(doc, subject, expect)?;
    if let Some(conditions) = child(doc, assertion, SAML, "Conditions") {
        if let Some(nb) = time(doc, conditions, "NotBefore")?
            && !after(expect.now, nb)
        {
            return Err("the assertion is not yet valid".to_owned());
        }
        if let Some(noa) = time(doc, conditions, "NotOnOrAfter")? {
            if !before(expect.now, noa) {
                return Err("the assertion has expired".to_owned());
            }
            usable_until = usable_until.min(noa);
        }
        audience(doc, conditions, expect.sp)?;
    }
    Ok(usable_until.saturating_add(DRIFT))
}

/// The latest `NotOnOrAfter` of the bearer confirmations that fit; at least one must.
fn bearer(doc: &Document, subject: usize, expect: &Expect<'_>) -> Result<i64, String> {
    let mut why = "no bearer SubjectConfirmation".to_owned();
    let mut best: Option<i64> = None;
    for confirmation in children(doc, subject, SAML, "SubjectConfirmation") {
        if doc.attr(confirmation, "Method") != Some(BEARER) {
            continue;
        }
        match confirmation_fits(doc, confirmation, expect) {
            Ok(noa) => best = Some(best.map_or(noa, |b| b.max(noa))),
            Err(e) => why = e,
        }
    }
    best.ok_or(why)
}

fn confirmation_fits(
    doc: &Document,
    confirmation: usize,
    expect: &Expect<'_>,
) -> Result<i64, String> {
    let data = child(doc, confirmation, SAML, "SubjectConfirmationData")
        .ok_or_else(|| "a bearer confirmation without data".to_owned())?;
    in_response_to(doc.attr(data, "InResponseTo"), expect.request_id)?;
    match doc.attr(data, "Recipient") {
        Some(r) if r == expect.acs => {}
        Some(r) => return Err(format!("the Recipient [{r}] is not the ACS URL")),
        None => return Err("a bearer confirmation without a Recipient".to_owned()),
    }
    let noa = time(doc, data, "NotOnOrAfter")?
        .ok_or_else(|| "a bearer confirmation without NotOnOrAfter".to_owned())?;
    if !before(expect.now, noa) {
        return Err("the bearer confirmation has expired".to_owned());
    }
    if let Some(nb) = time(doc, data, "NotBefore")?
        && !after(expect.now, nb)
    {
        return Err("the bearer confirmation is not yet valid".to_owned());
    }
    Ok(noa)
}

/// Every `AudienceRestriction` must name the SP; none at all is accepted, as in stock.
fn audience(doc: &Document, conditions: usize, sp: &str) -> Result<(), String> {
    for restriction in children(doc, conditions, SAML, "AudienceRestriction") {
        let named = children(doc, restriction, SAML, "Audience")
            .any(|a| doc.text(a).is_some_and(|t| t.trim() == sp));
        if !named {
            return Err(format!("the audience does not include [{sp}]"));
        }
    }
    Ok(())
}

/// The first `AuthnStatement`'s session, refused once `SessionNotOnOrAfter` has passed.
///
/// # Errors
///
/// A bad time, or a session that has ended.
pub fn session(doc: &Document, assertion: usize, now: i64) -> Result<Session, String> {
    let Some(statement) = child(doc, assertion, SAML, "AuthnStatement") else {
        return Ok(Session::default());
    };
    let end = time(doc, statement, "SessionNotOnOrAfter")?;
    if let Some(end) = end
        && !before(now, end)
    {
        return Err("the session has ended".to_owned());
    }
    Ok(Session {
        index: doc.attr(statement, "SessionIndex").map(str::to_owned),
        end,
    })
}
