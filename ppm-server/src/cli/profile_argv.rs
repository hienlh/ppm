//! Pre-subcommand `--profile` / `--instance` argv extraction and validation
//! (`b22b8718:src/cli/utils/profile-argv.ts`).

pub const PROFILE_ENV: &str = "PPM_PROFILE";
pub const INSTANCE_ENV: &str = "PPM_INSTANCE_ID";

pub fn is_valid_profile_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 || name.contains("..") {
        return false;
    }
    let bytes = name.as_bytes();
    bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileArgv {
    /// `argv` with leading `--profile` and `--instance` tokens removed (includes `argv[0]`).
    pub argv: Vec<String>,
    pub profile: Option<String>,
    pub instance: Option<String>,
}

/// Reads `--profile` and `--instance` only from flags before the first subcommand (or `--`).
/// Expects `argv[0]` to be the executable path (matching `std::env::args()`).
pub fn extract_profile_argv(argv: &[String]) -> Result<ProfileArgv, String> {
    let mut out = ProfileArgv {
        argv: argv.first().cloned().into_iter().collect(),
        profile: None,
        instance: None,
    };
    let mut i = 1;
    while i < argv.len() {
        let tok = &argv[i];
        if tok == "--" || !tok.starts_with('-') {
            break;
        }
        let (flag, inline_val) = match tok.find('=') {
            Some(eq) if eq > 0 => (&tok[..eq], Some(&tok[eq + 1..])),
            _ => (tok.as_str(), None),
        };
        if flag != "--profile" && flag != "--instance" {
            out.argv.push(tok.clone());
            i += 1;
            continue;
        }
        let value = match inline_val {
            Some(v) => v.to_owned(),
            None => {
                let Some(next) = argv.get(i + 1) else {
                    return Err(format!("{flag} needs a value"));
                };
                if next.starts_with('-') {
                    return Err(format!("{flag} needs a value"));
                }
                i += 1;
                next.clone()
            }
        };
        if flag == "--profile" {
            out.profile = Some(value);
        } else {
            out.instance = Some(value);
        }
        i += 1;
    }
    out.argv.extend_from_slice(&argv[i..]);
    Ok(out)
}

/// Resolves the active profile from `--profile`, else `PPM_PROFILE`, else `None` (default).
/// `"default"` and `""` resolve to `None`.
pub fn resolve_cli_profile(
    flag: Option<&str>,
    env_val: Option<&str>,
) -> Result<Option<String>, String> {
    let raw = flag.or(env_val).unwrap_or("");
    if raw.is_empty() || raw == "default" {
        return Ok(None);
    }
    if !is_valid_profile_name(raw) {
        return Err(format!(
            "Invalid profile name \"{raw}\": letters, digits, \".\", \"_\" and \"-\", up to 32 characters, starting with a letter or digit"
        ));
    }
    Ok(Some(raw.to_owned()))
}

/// Checks a command's own `--profile` flag against the pre-subcommand/env profile.
pub fn command_profile(
    own: Option<&str>,
    chosen: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(own) = own.filter(|s| !s.is_empty()) else {
        return Ok(chosen.map(str::to_owned));
    };
    let named = resolve_cli_profile(Some(own), None)?;
    if let Some(ch) = chosen {
        if named.as_deref() != Some(ch) {
            return Err(format!(
                "Two profiles were given: \"{ch}\" (before the command or PPM_PROFILE) and \"{own}\" (--profile). Use one."
            ));
        }
    }
    Ok(named)
}

/// Resolves the effective DB profile from a pre-subcommand `--profile`, a subcommand `--profile`,
/// and `PPM_PROFILE` (`resolveCliProfile` + `commandProfile`).
pub fn resolve_command_profile(
    global_flag: Option<&str>,
    sub_flag: Option<&str>,
    env_profile: Option<&str>,
) -> Result<Option<String>, String> {
    let chosen = resolve_cli_profile(global_flag, env_profile)?;
    command_profile(sub_flag, chosen.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn extract_reads_only_leading_profile_and_instance() {
        let parsed = extract_profile_argv(&s(&[
            "ppm",
            "--profile",
            "dev",
            "--instance=abc123",
            "start",
            "--profile",
            "other",
        ]))
        .unwrap();
        assert_eq!(parsed.profile.as_deref(), Some("dev"));
        assert_eq!(parsed.instance.as_deref(), Some("abc123"));
        assert_eq!(parsed.argv, s(&["ppm", "start", "--profile", "other"]));

        assert_eq!(
            extract_profile_argv(&s(&["ppm", "--profile"])),
            Err("--profile needs a value".into())
        );
        assert_eq!(
            extract_profile_argv(&s(&["ppm", "--instance", "--json"])),
            Err("--instance needs a value".into())
        );
    }

    #[test]
    fn resolve_profile_validates_and_normalizes_default() {
        assert_eq!(resolve_cli_profile(None, None), Ok(None));
        assert_eq!(resolve_cli_profile(Some("default"), None), Ok(None));
        assert_eq!(resolve_cli_profile(None, Some("dev")), Ok(Some("dev".into())));
        assert!(resolve_cli_profile(Some("../bad"), None).is_err());
        assert!(resolve_cli_profile(Some("-bad"), None).is_err());
        assert!(resolve_cli_profile(Some("a..b"), None).is_err());

        assert_eq!(command_profile(Some("dev"), Some("dev")), Ok(Some("dev".into())));
        assert!(command_profile(Some("prod"), Some("dev")).is_err());

        // Explicit global `default` overrides `PPM_PROFILE=dev`; whitespace-padded names are rejected.
        assert_eq!(
            resolve_command_profile(Some("default"), None, Some("dev")),
            Ok(None)
        );
        assert!(resolve_command_profile(None, Some("default"), Some("dev")).is_err());
        assert!(resolve_command_profile(Some("   "), None, None).is_err());
        assert!(resolve_command_profile(Some(" dev "), None, None).is_err());
        assert!(resolve_command_profile(None, Some("   "), None).is_err());
        assert!(resolve_command_profile(None, Some(" dev "), None).is_err());
        assert!(resolve_command_profile(None, None, Some("   ")).is_err());
        assert!(resolve_command_profile(None, None, Some(" dev ")).is_err());
    }
}
