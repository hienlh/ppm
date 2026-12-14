//! Commander's check of a lifecycle command's arguments, before the banner and before any work
//! (`ppm start --bogus` is `error: unknown option '--bogus'` on stderr, exit 1, no banner, with a
//! "Did you mean" hint, as TS 0.27 answers). The commands still read their own arguments after this.

use super::{
    family_help,
    slice_d::cmdr::{self, Cmd},
};
use crate::ops::upgrade::VERSION;

pub(super) fn declaration(name: &str) -> Cmd {
    match name {
        "start" => family_help::start_cmd(),
        "stop" => family_help::stop_cmd(),
        "down" => family_help::down_cmd(),
        "restart" => family_help::restart_cmd(),
        "open" => family_help::open_cmd(),
        "upgrade" => family_help::upgrade_cmd(),
        "report" => family_help::report_cmd(),
        "init" => family_help::init_cmd(),
        other => unreachable!("not a lifecycle command: {other}"),
    }
}

/// `Err` is what Commander prints and the exit code (help answers on stdout with 0).
pub(super) fn check(name: &str, args: &[String]) -> Result<(), cmdr::Exit> {
    let root = Cmd::program("ppm", "Personal Project Manager — mobile-first web IDE", VERSION).sub(declaration(name));
    let mut argv = vec![name.to_owned()];
    argv.extend(args.iter().cloned());
    cmdr::parse(&root, &argv).map(|_| ())
}

pub(super) fn run(name: &str, args: &[String]) {
    if let Err(exit) = check(name, args) {
        exit.emit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(name: &str, args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let exit = check(name, &args).expect_err("refused");
        assert_eq!(exit.code, 1, "{name} {args:?}");
        assert_eq!(exit.stdout, "");
        exit.stderr
    }

    #[test]
    fn an_unknown_option_is_refused_as_commander_does_for_every_lifecycle_command() {
        for name in ["start", "stop", "down", "restart", "open", "upgrade", "report", "init"] {
            assert_eq!(refused(name, &["--bogus"]), "error: unknown option '--bogus'\n", "{name}");
        }
        assert_eq!(refused("start", &["--minimul"]), "error: unknown option '--minimul'\n(Did you mean --minimal?)\n");
        assert_eq!(refused("stop", &["--al"]), "error: unknown option '--al'\n(Did you mean --all?)\n");
        assert_eq!(refused("upgrade", &["--chek"]), "error: unknown option '--chek'\n(Did you mean --check?)\n");
    }

    #[test]
    fn a_surplus_operand_is_refused() {
        assert_eq!(refused("stop", &["now"]), "error: too many arguments for 'stop'. Expected 0 arguments but got 1.\n");
    }

    #[test]
    fn declared_options_pass_and_help_answers_on_stdout() {
        let ok = |name: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            check(name, &args)
        };
        assert!(ok("start", &["--minimal", "-p", "8483", "--profile", "dev", "-s"]).is_ok());
        assert!(ok("start", &["--port=8483"]).is_ok());
        assert!(ok("stop", &["-a", "--kill"]).is_ok());
        assert!(ok("restart", &["--force", "--reason", "watchdog"]).is_ok());
        assert!(ok("start", &["--reason", "upgrade: install build 7d104e6a4 (card e9bcb482)"]).is_ok());
        assert!(ok("stop", &["--kill", "--reason=swap for ppm/283"]).is_ok());
        assert!(ok("down", &["--reason", "rollback"]).is_ok());
        assert!(ok("init", &["-y", "--no-auth", "--scan", "/x", "--device-name", "n"]).is_ok());
        let help = ok("stop", &["--help"]).expect_err("help");
        assert_eq!(help.code, 0);
        assert!(help.stdout.starts_with("Usage: ppm stop [options]"), "{}", help.stdout);
        // `-s` is `--share` on start, but init has no short for --scan: TS refuses it.
        assert_eq!(refused("init", &["-s", "/x"]), "error: unknown option '-s'\n");
    }

    #[test]
    fn a_value_option_without_its_value_is_refused() {
        assert_eq!(refused("start", &["--port"]), "error: option '-p, --port <port>' argument missing\n");
        assert_eq!(refused("restart", &["--reason"]), "error: option '--reason <text>' argument missing\n");
    }
}
