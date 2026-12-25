//! The server of the application installed on this computer, which serves instead of the one in
//! the Claude Desktop extension (packaging/mcpb) when it is newer.
//!
//! The extension has a copy of the server of its own, and nothing updates it: Claude Desktop
//! updates only the extensions of its directory. The application updates itself, and the server
//! that comes with it (crates/gui/src/update.rs). So the extension starts its copy with
//! [`OPTION`], and updating the application updates what the extension runs.
//!
//! The copy of the extension serves in all other cases: no application, one that is not newer,
//! or a server that does not start. Only one of the two can read the messages of the client, so
//! the installed one is first asked for its version, which also shows that it starts.
//!
//! The extension may stay as it is for years, while the application is updated. So every later
//! version must accept the options of its manifest, and begin the answer to `--version` with
//! `scantailor-mcp` and the version.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use semver::Version;

/// The option of the manifest of the extension. The installed server does not get it: it is
/// the one to serve.
pub const OPTION: &str = "--prefer-installed";

/// How long an installed server may take to tell its version: far less, unless an antivirus
/// looks at it first.
const ANSWER_TIME: Duration = Duration::from_secs(10);

/// An installed server: its program, and the version its installer recorded, if it did.
type Installed = (PathBuf, Option<Version>);

/// Has a newer server that is installed on this computer serve with `args`, in the place of
/// this one. Returns when this one is to serve.
pub fn serve_instead(args: &[OsString]) {
    let this =
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the version of the package is semver");
    let found = installed();
    if found.is_empty() {
        eprintln!("scantailor-mcp: ScanTailor Rust is not installed");
    }
    if let Some((version, program)) = choose(found, &this, |program| ask(program, ANSWER_TIME)) {
        let path = program.display();
        eprintln!("scantailor-mcp: the installed {version} serves instead of this {this}: {path}");
        let e = run_instead(&program, args);
        eprintln!("scantailor-mcp: cannot start {path}: {e}");
    }
    eprintln!("scantailor-mcp: this {this} serves");
}

/// The newest of the `found` servers that is newer than `this` one and starts, with its version.
/// `ask` asks a program for its version.
fn choose(
    found: Vec<Installed>,
    this: &Version,
    ask: impl Fn(&Path) -> Result<Version>,
) -> Option<(Version, PathBuf)> {
    found
        .into_iter()
        .filter_map(|(program, recorded)| {
            // A version that is recorded, and not newer, saves starting the program.
            let version = match recorded.filter(|v| v <= this) {
                Some(v) => Ok(v),
                None => ask(&program),
            };
            let path = program.display();
            match version {
                Ok(v) if v > *this => return Some((v, program)),
                Ok(v) => eprintln!("scantailor-mcp: the installed {v} is not newer: {path}"),
                Err(e) => eprintln!("scantailor-mcp: {path} does not start: {e:#}"),
            }
            None
        })
        .max_by(|a, b| a.0.cmp(&b.0))
}

/// The servers installed on this computer. Debug builds take the program that
/// `SCANTAILOR_INSTALLED_MCP` names for the only one, when it is set, for the tests.
fn installed() -> Vec<Installed> {
    let mut found = applications();
    #[cfg(debug_assertions)]
    if let Some(program) = std::env::var_os("SCANTAILOR_INSTALLED_MCP") {
        found = vec![(program.into(), None)];
    }
    // A name without a folder would be looked for in the PATH.
    found.retain(|(program, _)| program.is_absolute() && program.is_file());
    found
}

/// The key of the uninstaller, in HKLM when the application was installed for all users, else in
/// HKCU: the AppId of packaging/windows/scantailor-rust.iss, and what Inno Setup adds to it.
#[cfg(any(windows, test))]
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{CA4CB07C-38BE-4934-A315-DC3D7A5FA659}_is1";

/// Where the Windows installer put the application, and its version.
#[cfg(windows)]
fn applications() -> Vec<Installed> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(|root| {
            let key = RegKey::predef(root).open_subkey(UNINSTALL_KEY).ok()?;
            let folder: OsString = key.get_value("InstallLocation").ok()?;
            let version: Option<String> = key.get_value("DisplayVersion").ok();
            Some((
                Path::new(&folder).join("scantailor-mcp.exe"),
                version.and_then(|v| Version::parse(&v).ok()),
            ))
        })
        .collect()
}

/// The application in the folders for applications, that of all users and that of the user.
#[cfg(target_os = "macos")]
fn applications() -> Vec<Installed> {
    let user = std::env::home_dir().map(|home| home.join("Applications"));
    [Some(PathBuf::from("/Applications")), user]
        .into_iter()
        .flatten()
        .map(|folder| {
            let program = folder.join("ScanTailor Rust.app/Contents/MacOS/scantailor-mcp");
            (program, None)
        })
        .collect()
}

/// Nothing installs the application on the other systems, and they have no extension.
#[cfg(not(any(windows, target_os = "macos")))]
fn applications() -> Vec<Installed> {
    Vec::new()
}

/// Asks the server `program` for its version, and waits for the answer for `time` at most.
fn ask(program: &Path, time: Duration) -> Result<Version> {
    let mut server = Command::new(program)
        .arg("--version")
        // Those of this process belong to the client and the server that will serve.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let asked = Instant::now();
    let status = loop {
        if let Some(status) = server.try_wait()? {
            break status;
        }
        if asked.elapsed() > time {
            let _ = server.kill();
            let _ = server.wait();
            bail!("no answer in {time:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(status.success(), "{status}");
    let mut answer = String::new();
    if let Some(mut stdout) = server.stdout.take() {
        stdout.read_to_string(&mut answer)?;
    }
    parse_answer(&answer).with_context(|| format!("unexpected answer {answer:?}"))
}

/// The version in the answer to `--version`: a later server may say more after it.
fn parse_answer(answer: &str) -> Option<Version> {
    let version = answer.strip_prefix("scantailor-mcp ")?;
    Version::parse(version.split_whitespace().next()?).ok()
}

/// Runs `program` in the place of this process, with its standard input and output. Returns only
/// when it does not start: why.
#[cfg(unix)]
fn run_instead(program: &Path, args: &[OsString]) -> io::Error {
    use std::os::unix::process::CommandExt;
    Command::new(program).args(args).exec()
}

/// Runs `program` in the place of this process, with its standard input and output. Returns only
/// when it does not start: why. Windows cannot replace the program of a process: this one waits
/// for the end of the other, and gives its exit code.
#[cfg(windows)]
fn run_instead(program: &Path, args: &[OsString]) -> io::Error {
    let mut server = match Command::new(program).args(args).spawn() {
        Ok(server) => server,
        Err(e) => return e,
    };
    if let Err(e) = end_with_this(&server) {
        eprintln!("scantailor-mcp: the installed server may outlive this one: {e}");
    }
    let status = server.wait();
    std::process::exit(status.ok().and_then(|s| s.code()).unwrap_or(1))
}

/// Has Windows end `server` when this process ends in any way. The server ends by itself when
/// the client closes its standard input; but a client that does not wait for that ends the
/// process it started, this one.
#[cfg(windows)]
fn end_with_this(server: &std::process::Child) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the pointers are null, which the first call allows, or to `limits`, whose size is
    // given; the handles are that of the job just made, and that of `server`, which is open. The
    // job is left open: it is the end of this process that closes it.
    let done = unsafe {
        let job = CreateJobObjectW(null(), null());
        !job.is_null()
            && SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) != 0
            && AssignProcessToJobObject(job, server.as_raw_handle()) != 0
    };
    if done {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    /// Which of the `found` servers (program, version recorded, version it answers or nothing
    /// when it does not start) takes the place of the version 0.4.0, and which were started to
    /// know it.
    fn chosen(found: &[(&str, Option<&str>, Option<&str>)]) -> (Option<String>, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let installed = found
            .iter()
            .map(|(program, recorded, _)| (PathBuf::from(program), recorded.map(v)))
            .collect();
        let choice = choose(installed, &v("0.4.0"), |program| {
            let name = program.to_str().unwrap();
            asked.borrow_mut().push(name.to_string());
            let (.., answer) = found.iter().find(|(p, ..)| *p == name).unwrap();
            answer.map(v).context("it does not start")
        });
        let choice = choice.map(|(version, program)| format!("{} {version}", program.display()));
        (choice, asked.into_inner())
    }

    #[test]
    fn only_a_newer_server_that_starts_is_chosen() {
        let choice = |recorded, answer| chosen(&[("a", recorded, answer)]).0;
        assert_eq!(chosen(&[]).0, None);
        // As the Windows installer records it, and where nothing does (macOS).
        for recorded in [true, false] {
            let choice = |version| choice(recorded.then_some(version), Some(version));
            assert_eq!(choice("0.3.1"), None);
            assert_eq!(choice("0.4.0"), None);
            assert_eq!(choice("0.4.1").as_deref(), Some("a 0.4.1"));
            assert_eq!(choice("0.10.0").as_deref(), Some("a 0.10.0"));
            // Before the version it leads to, and after the one before.
            assert_eq!(choice("0.4.0-beta.1"), None);
            assert_eq!(choice("0.5.0-beta.1").as_deref(), Some("a 0.5.0-beta.1"));
        }
        assert_eq!(choice(Some("0.5.0"), None), None);
        assert_eq!(choice(None, None), None);
        // The program has the last word.
        assert_eq!(choice(Some("0.5.0"), Some("0.4.0")), None);
        assert_eq!(
            choice(Some("0.5.0"), Some("0.6.0")).as_deref(),
            Some("a 0.6.0")
        );
    }

    /// Installed for all users and for this one.
    #[test]
    fn the_newest_of_two_is_chosen() {
        let (old, new) = (("a", None, Some("0.5.0")), ("b", None, Some("0.6.0")));
        assert_eq!(chosen(&[old, new]).0.as_deref(), Some("b 0.6.0"));
        assert_eq!(chosen(&[new, old]).0.as_deref(), Some("b 0.6.0"));
        let broken = ("b", Some("0.6.0"), None);
        assert_eq!(chosen(&[broken, old]).0.as_deref(), Some("a 0.5.0"));
    }

    /// Clients start the server with every session: a program that will not serve is not
    /// started when its version is recorded.
    #[test]
    fn a_recorded_version_that_is_not_newer_is_enough() {
        assert!(chosen(&[("a", Some("0.3.1"), None)]).1.is_empty());
        assert!(chosen(&[("a", Some("0.4.0"), None)]).1.is_empty());
        assert_eq!(chosen(&[("a", Some("0.4.1"), None)]).1, ["a"]);
        assert_eq!(chosen(&[("a", None, Some("0.3.1"))]).1, ["a"]);
    }

    #[test]
    fn answers_of_servers() {
        assert_eq!(parse_answer("scantailor-mcp 0.3.1\r\n"), Some(v("0.3.1")));
        assert_eq!(
            parse_answer("scantailor-mcp 1.0.0-beta.2\n"),
            Some(v("1.0.0-beta.2"))
        );
        assert_eq!(
            parse_answer("scantailor-mcp 1.2.3 (1a2b3c4, 2027-05-01)\nmore\n"),
            Some(v("1.2.3"))
        );
        for other in ["", "0.3.1", "scantailor-cli 0.3.1", "scantailor-mcp ", "?"] {
            assert_eq!(parse_answer(other), None, "{other:?}");
        }
    }

    /// A program that does not answer does not keep the client waiting.
    #[test]
    fn a_server_that_hangs_is_given_up() {
        let dir = std::env::temp_dir().join(format!("st-hangs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Some 10 seconds, without a second process that would go on after the end of the first.
        let (name, script) = if cfg!(windows) {
            ("hangs.cmd", "@for /l %%i in (1,1,20000000) do @rem\r\n")
        } else {
            ("hangs", "#!/bin/sh\nexec sleep 10\n")
        };
        let program = dir.join(name);
        std::fs::write(&program, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let all = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&program, all).unwrap();
        }
        let asked = Instant::now();
        let e = ask(&program, Duration::from_millis(200)).unwrap_err();
        assert!(e.to_string().contains("no answer"), "{e:#}");
        assert!(asked.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The key is that of the installer, which must never change it.
    #[test]
    fn the_key_is_that_of_the_installer() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packaging/windows/scantailor-rust.iss"
        );
        let script = std::fs::read_to_string(path).unwrap();
        // Inno Setup writes a brace as two.
        let id = script
            .lines()
            .find_map(|line| line.strip_prefix("AppId={"))
            .unwrap();
        assert!(UNINSTALL_KEY.ends_with(&format!(r"\{id}_is1")), "{id}");
    }
}
