//! Public authentication reasons are a fixed vocabulary: never return client JSON, keys or IDs.
use crate::service_messages::ByeReason;

pub fn reason(detail: &str) -> ByeReason {
    match detail {
        "no such passkey on this path" => ByeReason::AuthUnknownCredential,
        "this passkey was enrolled for the other path" => ByeReason::AuthWrongPath,
        "signature counter went backwards" => ByeReason::AuthCounter,
        "signature does not verify" | "ES256 signature is not DER" | "EdDSA signature is not 64 bytes" => ByeReason::AuthSignature,
        "user presence flag missing" | "user verification flag missing" => ByeReason::AuthUserVerification,
        "challenge does not match this connection" | "challenge expired" => ByeReason::AuthChallenge,
        "backup eligibility changed" | "backup state requires backup eligibility" => ByeReason::AuthBackupFlags,
        "rpIdHash does not match" | "rpId is not this machine" => ByeReason::AuthRpId,
        "no live code matches" => ByeReason::AuthInvalidCode,
        _ if detail.starts_with("origin ") || detail.contains("frame") => ByeReason::AuthOrigin,
        _ => ByeReason::AuthInvalidResponse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failures_are_specific_without_echoing_untrusted_data() {
        let cases = [
            ("no such passkey on this path", ByeReason::AuthUnknownCredential),
            ("this passkey was enrolled for the other path", ByeReason::AuthWrongPath),
            ("origin https://untrusted.invalid is not the enrolled origin", ByeReason::AuthOrigin),
            ("rpIdHash does not match", ByeReason::AuthRpId),
            ("signature counter went backwards", ByeReason::AuthCounter),
            ("signature does not verify", ByeReason::AuthSignature),
            ("user verification flag missing", ByeReason::AuthUserVerification),
            ("challenge does not match this connection", ByeReason::AuthChallenge),
            ("backup eligibility changed", ByeReason::AuthBackupFlags),
            ("no live code matches", ByeReason::AuthInvalidCode),
            ("bad base64url", ByeReason::AuthInvalidResponse),
        ];
        for (input, expected) in cases { assert_eq!(reason(input), expected); }
    }
}
