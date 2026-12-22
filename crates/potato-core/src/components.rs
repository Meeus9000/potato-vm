//! Downloads what the VM needs besides macOS: the bootloader and the graphics
//! files, from the projects that make them.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::{
    Vm,
    graphics::{self, Graphics},
    opencore,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const MB: u64 = 1024 * 1024;
pub(crate) const FOLDER: &str = "downloads";

/// One file of a release on GitHub. The version is fixed, so everyone gets the
/// files that this app was tested with, and the checksum proves that nobody
/// changed them. To update one, change all fields and install macOS with it.
struct Release {
    name: &'static str,
    project: &'static str,
    version: &'static str,
    file: &'static str,
    size: u64,
    sha256: &'static str,
}

const OPENCORE: Release = Release {
    name: "OpenCore",
    project: "acidanthera/OpenCorePkg",
    version: "1.0.8",
    file: "OpenCore-1.0.8-RELEASE.zip",
    size: 10_544_084,
    sha256: "2011e8b7216ecb2645d97ea710df965947edd406846e92050b9bc4190be6d27b",
};
const LILU: Release = Release {
    name: "Lilu",
    project: "acidanthera/Lilu",
    version: "1.7.2",
    file: "Lilu-1.7.2-RELEASE.zip",
    size: 781_360,
    sha256: "53967d7dcfaab01023a33df2e969a89522f13d6654a6a56ac4711b62dabf3ab8",
};
const VIRTUALSMC: Release = Release {
    name: "VirtualSMC",
    project: "acidanthera/VirtualSMC",
    version: "1.3.8",
    file: "VirtualSMC-1.3.8-RELEASE.zip",
    size: 1_400_933,
    sha256: "2e29a8aaf91b4eb0bcdf5913ed17e70f5cf76531122acd4132eff7813a54de8b",
};
/// A weekly release. The project deletes its nightly releases after some days.
const REIMS_VGPU: Release = Release {
    name: "reims-vgpu",
    project: "steelbrain/reims-vgpu",
    version: "2026-12-14.9260837",
    file: "reims-vgpu-2026-12-14.9260837-windows-x86_64.zip",
    size: 365_973_446,
    sha256: "3685605facc2454cbd69d47d1e7eb67708bb978b1e8a586bfc08bc903e8de147",
};
const BOOTLOADER: [&Release; 3] = [&OPENCORE, &LILU, &VIRTUALSMC];

impl Release {
    fn url(&self) -> String {
        format!(
            "https://github.com/{}/releases/download/{}/{}",
            self.project, self.version, self.file
        )
    }
}

fn needs_graphics(vm: &Vm) -> bool {
    vm.config.accelerated() && Graphics::open(&vm.home).is_err()
}

fn missing(vm: &Vm) -> Vec<&'static Release> {
    let mut missing = Vec::new();
    if !vm.opencore().exists() {
        missing.extend(BOOTLOADER);
    }
    if needs_graphics(vm) {
        missing.push(&REIMS_VGPU);
    }
    missing
}

/// Tells the user what `set_up` would download, if anything.
pub fn notice(vm: &Vm) -> Option<String> {
    let missing = missing(vm);
    let names: Vec<_> = missing.iter().map(|release| release.name).collect();
    let size: u64 = missing.iter().map(|release| release.size).sum();
    (!missing.is_empty()).then(|| {
        format!(
            "This also downloads {} from GitHub, {} MB.",
            names.join(", "),
            size.div_ceil(MB)
        )
    })
}

/// Downloads and sets up what is missing. Leaves everything else as it is.
pub fn set_up(vm: &Vm, progress: &dyn Fn(String)) -> Result<()> {
    if !vm.opencore().exists() {
        build_opencore(vm, opencore::BOOT_ARGS, progress)?;
    }
    if needs_graphics(vm) {
        install_graphics(vm, progress)?;
    }
    Ok(())
}

/// Downloads the parts of the bootloader and builds its folder.
pub fn build_opencore(vm: &Vm, boot_args: &str, progress: &dyn Fn(String)) -> Result<()> {
    let target = vm.opencore();
    ensure!(!target.exists(), "{} already exists", target.display());
    with_files(vm, BOOTLOADER, progress, |[opencore, lilu, virtualsmc]| {
        progress("Making the bootloader".into());
        let archives = opencore::Archives {
            opencore,
            lilu,
            virtualsmc,
        };
        opencore::build(&archives, &target, boot_args)
    })
}

/// Downloads reims-vgpu and unpacks it. Replaces an older copy.
pub fn install_graphics(vm: &Vm, progress: &dyn Fn(String)) -> Result<()> {
    vm.ensure_stopped()?;
    with_files(vm, [&REIMS_VGPU], progress, |[archive]| {
        progress("Unpacking the graphics files".into());
        graphics::install(archive, &vm.home).map(drop)
    })
}

/// Runs `action` with the downloaded files, and deletes them after it worked.
fn with_files<const N: usize>(
    vm: &Vm,
    releases: [&Release; N],
    progress: &dyn Fn(String),
    action: impl FnOnce([&Path; N]) -> Result<()>,
) -> Result<()> {
    let folder = vm.home.join(FOLDER);
    fs::create_dir_all(&folder).with_context(|| format!("cannot create {}", folder.display()))?;
    let agent = agent();
    let files = releases.map(|release| folder.join(release.file));
    for (release, file) in releases.into_iter().zip(&files) {
        fetch(&agent, &release.url(), release, file, progress)
            .with_context(|| format!("cannot download {}", release.name))?;
    }
    action(files.each_ref().map(PathBuf::as_path))?;
    for file in files {
        let _ = fs::remove_file(file);
    }
    // Stays when something else is in it.
    let _ = fs::remove_dir(folder);
    Ok(())
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("potato-vm")
        .timeout_connect(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .build()
        .into()
}

/// Downloads one file and checks it. Keeps a good copy from an earlier try.
fn fetch(
    agent: &ureq::Agent,
    url: &str,
    release: &Release,
    target: &Path,
    progress: &dyn Fn(String),
) -> Result<()> {
    if File::open(target).is_ok_and(|file| copy(file, release, None, &|_| ()).is_ok()) {
        return Ok(());
    }
    let report = |done: u64| {
        progress(format!(
            "Downloading {}: {} of {} MB",
            release.name,
            done / MB,
            release.size.div_ceil(MB)
        ));
    };
    report(0);
    let response = agent.get(url).call().context("GitHub does not answer")?;
    let partial = target.with_extension("partial");
    let file =
        File::create(&partial).with_context(|| format!("cannot create {}", partial.display()))?;
    let source = response.into_body().into_reader();
    if let Err(error) = copy(source, release, Some(file), &report) {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    fs::rename(&partial, target).context("cannot save the download")
}

/// Reads a whole file, writes it to `target` if there is one, and fails unless
/// it is exactly the file of this release.
fn copy(
    source: impl Read,
    release: &Release,
    mut target: Option<File>,
    report: &dyn Fn(u64),
) -> Result<()> {
    const REPORT_EVERY: u64 = 10 * MB;
    // One byte more than expected is enough to notice a wrong file.
    let mut source = source.take(release.size + 1);
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut done = 0;
    loop {
        let count = source
            .read(&mut buffer)
            .context("the download stopped; try again")?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        if let Some(file) = &mut target {
            file.write_all(&buffer[..count])
                .context("cannot save the download")?;
        }
        let before = done;
        done += count as u64;
        if done / REPORT_EVERY > before / REPORT_EVERY {
            report(done);
        }
    }
    let found: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(
        done == release.size && found == release.sha256,
        "the download is damaged; try again"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const HELLO: Release = Release {
        name: "Hello",
        project: "",
        version: "",
        file: "hello.zip",
        size: 5,
        sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
    };

    /// Answers one request.
    fn serve(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let length = body.len();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
        });
        url
    }

    #[test]
    fn keeps_only_the_right_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.zip");
        let get = |url: &str| fetch(&agent(), url, &HELLO, &file, &|_| ());
        for (status, body) in [
            ("200 OK", "jello"),
            ("200 OK", "hello, but longer"),
            ("200 OK", "hell"),
            ("404 Not Found", "hello"),
        ] {
            assert!(get(&serve(status, body)).is_err(), "{status} {body}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        get(&serve("200 OK", "hello")).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"hello");

        // Nothing listens here, so this only works with the copy from before.
        get("http://127.0.0.1:1/").unwrap();
        fs::write(&file, "jello").unwrap();
        assert!(get("http://127.0.0.1:1/").is_err());
    }

    #[test]
    fn asks_only_for_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let mut vm = Vm::open(dir.path().into()).unwrap();
        let text = notice(&vm).unwrap();
        assert!(text.contains("OpenCore, Lilu, VirtualSMC, reims-vgpu"));
        assert!(text.contains("362 MB"), "{text}");

        vm.config.graphics = graphics::BASIC.into();
        assert!(!notice(&vm).unwrap().contains("reims-vgpu"));
        fs::create_dir(vm.opencore()).unwrap();
        assert_eq!(notice(&vm), None);
        // Needs no internet when nothing is missing.
        set_up(&vm, &|_| panic!("downloads something")).unwrap();
    }

    /// Needs the internet: `cargo test -- --ignored`.
    #[test]
    #[ignore = "asks GitHub"]
    fn github_still_has_the_files() {
        for release in BOOTLOADER.into_iter().chain([&REIMS_VGPU]) {
            let response = agent().head(release.url()).call().unwrap();
            let size = response.headers()["content-length"].to_str().unwrap();
            assert_eq!(size, release.size.to_string(), "{}", release.name);
        }
    }
}
