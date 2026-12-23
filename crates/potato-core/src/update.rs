//! Replaces this program with the latest release from GitHub.

use std::{
    fmt, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

/// GitHub answers with the address of the latest release.
const LATEST: &str = "https://github.com/Meeus9000/potato-vm/releases/latest";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Much more than the program needs, so a wrong file cannot fill the disk.
const MOST_BYTES: u64 = 200 * 1024 * 1024;

/// A version such as 0.1.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// The version of this program.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml has a normal version")
    }

    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| part.parse().ok());
        let version = Self([parts.next()??, parts.next()??, parts.next()??]);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// A version that is newer than this program, if there is one.
pub fn newer() -> Result<Option<Version>> {
    let latest = latest(LATEST)?;
    Ok((latest > Version::current()).then_some(latest))
}

fn latest(address: &str) -> Result<Version> {
    // The answer is a redirect that ends with the version, so nothing has to be
    // downloaded.
    let response = agent(0)
        .get(address)
        .call()
        .context("GitHub does not answer")?;
    response
        .headers()
        .get("location")
        .and_then(|address| address.to_str().ok())
        .and_then(|address| address.rsplit_once("/tag/v"))
        .and_then(|(_, version)| Version::parse(version))
        .context("GitHub does not say which version is the latest")
}

fn agent(redirects: u32) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("potato-vm")
        .timeout_connect(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        // A slow download may take longer, as long as something arrives.
        .timeout_per_read(Some(TIMEOUT))
        .max_redirects(redirects)
        .max_redirects_will_error(redirects > 0)
        .build()
        .into()
}

/// Downloads a version and puts it in the place of this program. Returns the
/// path to start it with.
pub fn install(version: Version, progress: &dyn Fn(String)) -> Result<PathBuf> {
    progress(format!("Downloading Potato VM {version}"));
    let address = LATEST.replace("/latest", &format!("/download/v{version}/potato.exe"));
    let new = download(&address)?;
    let program = std::env::current_exe()?;
    replace(&program, &new, |file| check(file, version))?;
    Ok(program)
}

/// Downloads the program and compares it with the checksum next to it.
fn download(address: &str) -> Result<Vec<u8>> {
    let agent = agent(10);
    let get = |address: &str, most: u64| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        agent
            .get(address)
            .call()
            .context("cannot download the new version")?
            .into_body()
            .into_reader()
            .take(most)
            .read_to_end(&mut bytes)
            .context("the download stopped; try again")?;
        Ok(bytes)
    };
    let checksum = get(&format!("{address}.sha256"), 1024)?;
    let program = get(address, MOST_BYTES)?;
    let found: String = Sha256::digest(&program)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(
        String::from_utf8_lossy(&checksum).split_whitespace().next() == Some(&found),
        "the download is damaged; try again"
    );
    Ok(program)
}

/// Whether the file starts on this PC and is the version it should be.
fn check(program: &Path, version: Version) -> Result<()> {
    let output = Command::new(program)
        .arg("--version")
        .output()
        .context("the new version does not start")?;
    let text = String::from_utf8_lossy(&output.stdout);
    ensure!(
        output.status.success() && text.trim() == format!("potato {version}"),
        "the new version does not start"
    );
    Ok(())
}

/// Windows can rename a program that runs, but not replace it. The old one keeps
/// running, and is deleted later.
fn replace(program: &Path, new: &[u8], check: impl Fn(&Path) -> Result<()>) -> Result<()> {
    let folder = program.parent().context("the program has no folder")?;
    clean_up(folder);
    let file = folder.join("potato.new.exe");
    let result = (|| {
        // On the disk for sure before it takes the place of the program.
        fs::File::create(&file)
            .and_then(|mut file| file.write_all(new).and_then(|()| file.sync_all()))
            .with_context(|| format!("cannot write {}", file.display()))?;
        check(&file)?;
        let old = (1..100)
            .map(|number| folder.join(old_name(number)))
            .find(|old| !old.exists())
            .context("close all Potato VM windows, shut down macOS, and try again")?;
        fs::rename(program, &old)
            .with_context(|| format!("cannot replace {}", program.display()))?;
        if let Err(error) = fs::rename(&file, program) {
            fs::rename(&old, program).context("cannot put the old version back")?;
            bail!("cannot replace {}: {error}", program.display());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&file);
    }
    result
}

/// `install.ps1` uses the first name too.
fn old_name(number: u32) -> String {
    if number == 1 {
        "potato.old.exe".into()
    } else {
        format!("potato.old{number}.exe")
    }
}

/// Deletes versions that an earlier update replaced.
pub fn delete_old() {
    if let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        clean_up(folder);
    }
}

/// Whether an update by this program or `install.ps1` made the file.
pub(crate) fn is_left_over(name: &str) -> bool {
    is_old(name) || ["potato.new.exe", "potato.new.exe.sha256"].contains(&name)
}

/// Whether a file next to the program is an older version of it.
fn is_old(name: &str) -> bool {
    name.strip_prefix("potato.old")
        .and_then(|rest| rest.strip_suffix(".exe"))
        .is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Deletes older versions, apart from those that still run.
fn clean_up(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_old) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

    /// Answers one request after the other, and returns the address.
    fn serve(answers: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        address
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn compares_versions() {
        let version = |text| Version::parse(text).unwrap();
        assert!(version("0.1.10") > version("0.1.9"));
        assert!(version("1.0.0") > version("0.9.9"));
        assert_eq!(version("0.1.2").to_string(), "0.1.2");
        assert_eq!(
            Version::current().to_string(),
            env!("CARGO_PKG_VERSION").to_string()
        );
        for text in ["", "1", "1.2", "1.2.3.4", "1.2.x", "v1.2.3"] {
            assert_eq!(Version::parse(text), None, "{text}");
        }
    }

    #[test]
    fn reads_the_latest_version() {
        let to = |target: &str| {
            serve(vec![format!(
                "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n"
            )])
        };
        let address = to("https://example.com/releases/tag/v3.4.5");
        assert_eq!(latest(&address).unwrap(), Version([3, 4, 5]));
        assert!(latest(&to("https://example.com/releases")).is_err());
        assert!(latest(&serve(vec![ok("")])).is_err());
    }

    #[test]
    fn refuses_a_damaged_download() {
        // The checksum of "hello".
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  potato.exe\n";
        // One request goes to `/file.sha256`, the other to `/file`.
        let file = |answers| format!("{}/file", serve(answers));
        let good = file(vec![ok(sum), ok("hello")]);
        assert_eq!(download(&good).unwrap(), b"hello");
        let bad = file(vec![ok(sum), ok("hellO")]);
        assert!(download(&bad).is_err());
        let empty = file(vec![ok(""), ok("hello")]);
        assert!(download(&empty).is_err());
    }

    #[test]
    fn replaces_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("potato.exe");
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap_or_default();
        fs::write(&program, "one").unwrap();

        assert!(replace(&program, b"bad", |_| bail!("it does not start")).is_err());
        assert_eq!(read("potato.exe"), "one");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        replace(&program, b"two", |_| Ok(())).unwrap();
        assert_eq!(
            (read("potato.exe"), read("potato.old.exe")),
            ("two".into(), "one".into())
        );
        replace(&program, b"three", |_| Ok(())).unwrap();
        assert_eq!(read("potato.exe"), "three");
        assert_eq!(read("potato.old.exe"), "two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn knows_older_versions() {
        for name in ["potato.old.exe", "potato.old2.exe", "potato.old17.exe"] {
            assert!(is_old(name), "{name}");
        }
        for name in [
            "potato.exe",
            "potato.new.exe",
            "potato.old-notes.exe",
            "old.exe",
        ] {
            assert!(!is_old(name), "{name}");
        }
    }
}
