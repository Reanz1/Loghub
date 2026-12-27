//! First-run setup: a one-time code printed at startup lets only the person
//! with console access create the admin account.

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::{
    ClientIp, JsonBody, MAX_PASSWORD_BYTES, MAX_USERNAME_CHARS, MIN_PASSWORD_CHARS, ct_eq, error,
    hash_password, internal, rate_limited, session,
};
use crate::state::AppState;
use crate::store::{self, StoreError};

/// Setup code characters (no 0/O, 1/I/L).
pub const ALPHABET: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A new random `XXXX-XXXX` code.
pub fn generate_code() -> String {
    // Rejection sampling: 248 = 8 * 31, so `b % 31` is uniform for b < 248.
    let mut out = String::with_capacity(9);
    let mut n = 0;
    while n < 8 {
        let mut buf = [0u8; 16];
        rand::fill(&mut buf);
        for b in buf.into_iter().filter(|&b| b < 248) {
            if n == 8 {
                break;
            }
            if n == 4 {
                out.push('-');
            }
            out.push(char::from(ALPHABET[usize::from(b % 31)]));
            n += 1;
        }
    }
    out
}

/// Constant-time compare; input may be lowercase or padded with spaces.
fn code_matches(expected: &str, given: &str) -> bool {
    ct_eq(expected, &given.trim().to_ascii_uppercase())
}

/// Trimmed username, or `None` if empty, too long or containing controls.
pub(crate) fn clean_username(raw: &str) -> Option<&str> {
    let u = raw.trim();
    let n = u.chars().count();
    ((1..=MAX_USERNAME_CHARS).contains(&n) && !u.chars().any(char::is_control)).then_some(u)
}

/// The length rules for a password being set.
pub(crate) fn check_new_password(password: &str) -> Result<(), Response> {
    let code = if password.len() > MAX_PASSWORD_BYTES {
        "password_too_long"
    } else if password.chars().count() < MIN_PASSWORD_CHARS {
        "password_too_short"
    } else {
        return Ok(());
    };
    Err(error(StatusCode::UNPROCESSABLE_ENTITY, code))
}

#[derive(Deserialize)]
pub(crate) struct SetupBody {
    code: String,
    username: String,
    password: String,
}

pub(crate) async fn setup(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<SetupBody>,
) -> Result<Response, Response> {
    let attempt = st.limiter.attempt(ip).map_err(rate_limited)?;
    let Some(expected) = st.current_setup_code() else {
        st.limiter.forgive(attempt);
        return Err(error(StatusCode::CONFLICT, "already_set_up"));
    };
    if !code_matches(&expected, &body.code) {
        return Err(error(StatusCode::FORBIDDEN, "bad_setup_code"));
    }
    st.limiter.forgive(attempt);

    let Some(username) = clean_username(&body.username) else {
        return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_username"));
    };
    check_new_password(&body.password)?;
    let username = username.to_string();
    let hash = hash_password(body.password).await?;
    match store::blocking(st.store.clone(), move |s| s.create_admin(&username, &hash)).await {
        Ok(()) => {}
        Err(StoreError::AlreadyExists) => {
            // Setup is over either way; the code must not stay usable.
            st.clear_setup_code();
            return Err(error(StatusCode::CONFLICT, "already_set_up"));
        }
        Err(e) => return Err(internal(e)),
    }
    st.clear_setup_code();
    tracing::info!("admin account created");

    let (cookie, csrf) = session::start(&st, false).await?;
    Ok((
        StatusCode::CREATED,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "csrf": csrf })),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_shape_and_spread() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let c = generate_code();
            assert_eq!(c.len(), 9);
            assert_eq!(c.as_bytes()[4], b'-');
            for (i, b) in c.bytes().enumerate() {
                if i != 4 {
                    assert!(ALPHABET.contains(&b), "{c}");
                    seen.insert(b);
                }
            }
        }
        // 1600 draws over 31 symbols: all should appear.
        assert_eq!(seen.len(), 31);
    }

    #[test]
    fn code_compare_normalizes_input() {
        assert!(code_matches("ABCD-EF23", " abcd-ef23 "));
        assert!(!code_matches("ABCD-EF23", "ABCD-EF24"));
        assert!(!code_matches("ABCD-EF23", "ABCDEF23"));
    }

    #[test]
    fn username_rules() {
        assert_eq!(clean_username("  bob "), Some("bob"));
        assert_eq!(clean_username("   "), None);
        assert_eq!(clean_username(&"é".repeat(64)).map(str::len), Some(128));
        assert_eq!(clean_username(&"u".repeat(65)), None);
        assert_eq!(clean_username("a\nb"), None);
    }
}
