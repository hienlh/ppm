//! Link-tracking values the secret guard must not take for a secret.
//!
//! A shared link carries long random-looking values that identify a click, not a person's credential: Facebook's
//! `fbclid=…`, `__cft__[0]=…` and `__tn__=…`, Google's `gclid`, Instagram's `igshid`, the `utm_*` family. The standalone
//! high-entropy rule in `secret_guard` used to refuse a message for holding one, so an unattended send with an ordinary
//! link needed approval. A value is skipped only when it sits in the query of a link under one of these names; the same
//! text under `access_token=`, `sig=` or `key=` is judged as before, and so is anything shaped like a real key.

/// Query parameters that only track a click or a share.
const TRACKING_PARAMS: &[&str] = &["fbclid", "__cft__", "__tn__", "gclid", "igshid", "si", "mibextid"];
/// Facebook's opaque post id (`story_fbid=pfbid…`, or `/posts/pfbid…`): never a credential.
const FACEBOOK_POST_ID: &str = "pfbid";

fn is_tracking_param(name: &str) -> bool {
    // `__cft__[0]` and `__cft__[1]`: the array index is part of the name in the link.
    let name = name.split('[').next().unwrap_or(name).to_ascii_lowercase();
    name.starts_with("utm_") || TRACKING_PARAMS.contains(&name.as_str())
}

/// Whether the run `text[start..end]` is a tracking value that the secret guard should let through.
pub(crate) fn is_tracking_value(text: &str, start: usize, end: usize) -> bool {
    if text[start..end].starts_with(FACEBOOK_POST_ID) {
        return true;
    }
    // The link's own text, back to the whitespace before it: the parameter is the last `?` or `&` segment in it.
    let word_start = text[..start].rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let before = &text[word_start..start];
    let Some(delimiter) = before.rfind(['?', '&']) else {
        return false;
    };
    let segment = &before[delimiter + 1..];
    segment.split_once('=').is_some_and(|(name, _)| is_tracking_param(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::secret_guard::find_secrets;

    /// Mixed-case run long enough to be taken for a token by shape; built here so no source line is a real value.
    const RUN: &str = "Zq8KfT3vLmX9pRb2YhNc7WdJ4sGa6EuV1oPiAxCyQtBz";

    fn kinds(text: &str) -> Vec<&'static str> {
        find_secrets(text).iter().map(|f| f.kind).collect()
    }

    #[test]
    fn a_long_facebook_link_with_tracking_values_passes() {
        let link = format!(
            "https://www.facebook.com/someone/posts/pfbid0{RUN}?__cft__[0]=AZ{RUN}&__tn__=%2CO%2CP-R&fbclid=IwAR{RUN}&mibextid=Nif5oz"
        );
        assert!(find_secrets(&link).is_empty(), "{:?}", find_secrets(&link));
        let shared = format!("Link bài: {link} nhờ anh xem giúp");
        assert!(find_secrets(&shared).is_empty(), "{:?}", find_secrets(&shared));
        let post_id = format!("https://www.facebook.com/permalink.php?story_fbid=pfbid0{RUN}&id=100");
        assert!(find_secrets(&post_id).is_empty(), "{:?}", find_secrets(&post_id));
    }

    #[test]
    fn utm_gclid_igshid_and_si_values_pass() {
        for param in ["utm_source", "utm_campaign", "UTM_Medium", "gclid", "igshid", "si"] {
            let link = format!("https://example.com/p?id=7&{param}={RUN}");
            assert!(find_secrets(&link).is_empty(), "{param}: {:?}", find_secrets(&link));
        }
    }

    #[test]
    fn the_same_run_under_a_credential_name_is_still_refused() {
        for param in ["access_token", "token", "key", "api_key", "secret", "password", "sig", "signature"] {
            let link = format!("https://example.com/p?utm_source=x&{param}={RUN}");
            assert!(!find_secrets(&link).is_empty(), "{param} slipped through");
        }
        // A tracking name earlier in the link does not excuse a later credential parameter.
        let mixed = format!("https://example.com/p?fbclid=IwAR{RUN}&access_token={RUN}");
        assert_eq!(kinds(&mixed), ["token assignment"], "{mixed}");
    }

    #[test]
    fn a_tracking_name_outside_a_link_query_excuses_nothing() {
        for said in [format!("fbclid={RUN}"), format!("here it is: gclid={RUN}"), format!("utm_source: {RUN}")] {
            assert_eq!(kinds(&said), ["high-entropy token"], "{said}");
        }
    }

    #[test]
    fn real_key_shapes_in_a_tracking_parameter_are_still_refused() {
        let gh = format!("ghp_{}", "Xk9Lm2Qr7Tv4Wz1Bn6Hc3Jd8Fs5Gp0AyEuIo");
        let aws = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
        for value in [gh, aws] {
            let link = format!("https://example.com/p?utm_source={value}");
            assert!(!find_secrets(&link).is_empty(), "{link}");
        }
    }
}
