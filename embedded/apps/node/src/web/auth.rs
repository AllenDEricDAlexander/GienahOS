//! Web session creation and cookie/CSRF validation.

use crate::{
    config::{try_random_salt_16, SESSION_LIFETIME_MS},
    IotState,
};
use gienah_service::{
    crypto::{self, hex_encode_lower},
    http::extract_cookie,
};

impl IotState {
    pub(super) fn begin_session(&mut self, now_ms: u32) -> Result<(), ()> {
        let s1 = try_random_salt_16()?;
        let s2 = try_random_salt_16()?;
        let _ = hex_encode_lower(&s1, &mut self.session_token);
        let _ = hex_encode_lower(&s2, &mut self.csrf_token);
        self.session_since_ms = now_ms;
        self.session_active = true;
        Ok(())
    }

    pub(super) fn has_valid_session(&mut self, cookie_hdr: &str, now_ms: u32) -> bool {
        if !self.session_active || now_ms.wrapping_sub(self.session_since_ms) >= SESSION_LIFETIME_MS
        {
            self.session_active = false;
            return false;
        }
        let Some(cookie_tok) = extract_cookie(cookie_hdr, "ESPSESSID") else {
            return false;
        };
        cookie_tok
            .as_bytes()
            .try_into()
            .ok()
            .is_some_and(|token| crypto::constant_time_eq_32(token, &self.session_token))
    }

    pub(super) fn has_valid_csrf(&mut self, cookie_hdr: &str, csrf_hdr: &str, now_ms: u32) -> bool {
        self.has_valid_session(cookie_hdr, now_ms)
            && csrf_hdr
                .as_bytes()
                .try_into()
                .ok()
                .is_some_and(|token| crypto::constant_time_eq_32(token, &self.csrf_token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_and_csrf_validation_respect_expiry_and_clock_wrap() {
        let mut state = IotState::new();
        const COOKIE: &str = "other=value; ESPSESSID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const CSRF: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let start = u32::MAX - 1;
        state.session_token = [b'a'; 32];
        state.csrf_token = [b'b'; 32];
        state.session_since_ms = start;
        state.session_active = true;

        assert!(state.has_valid_csrf(COOKIE, CSRF, 1));
        assert!(!state.has_valid_session("ESPSESSID=aaa", 1));
        assert!(!state.has_valid_csrf(COOKIE, "", 1));
        assert!(!state.has_valid_csrf(COOKIE, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 1));
        assert!(state.session_active);

        let expiry = start.wrapping_add(SESSION_LIFETIME_MS);
        assert!(state.has_valid_session(COOKIE, expiry - 1));
        assert!(!state.has_valid_csrf(COOKIE, CSRF, expiry));
        assert!(!state.session_active);
        assert!(!state.has_valid_session(COOKIE, expiry + 1));
    }
}
