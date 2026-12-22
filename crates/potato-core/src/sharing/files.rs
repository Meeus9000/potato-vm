//! The shared folder, as a WebDAV server. macOS can open one without extra
//! software.
//!
//! Software in macOS may be hostile. It can change everything in the folder,
//! but must not get out of it, fill the drive, or leave a file there that
//! Windows opens or trusts by itself.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::http::{Content, Request, Response};
use crate::host;

/// Where the folder is on the server.
pub const PREFIX: &str = "/folder";
/// Uploads get this name until they are complete.
const PARTIAL: &str = ".potato-";
const LEAST_FREE_GB: u64 = 10;
const MOST_ENTRIES: usize = 20_000;

type Answer = Result<Response, u16>;

/// Answers a request for a path below [`PREFIX`].
pub fn answer(root: &Path, request: &Request, body: &mut impl Read) -> Response {
    let answer = match &*request.method {
        "OPTIONS" => Ok(Response::new(200).header("DAV", "1, 2").header(
            "Allow",
            "OPTIONS, HEAD, GET, PUT, DELETE, MKCOL, MOVE, PROPFIND, LOCK, UNLOCK",
        )),
        "PROPFIND" => list(root, request),
        "GET" | "HEAD" => get(root, request),
        "PUT" => put(root, request, body),
        "DELETE" => delete(root, request),
        "MKCOL" => make_folder(root, request),
        "MOVE" => rename(root, request),
        // macOS writes only where it can lock. One macOS uses the folder, and
        // Windows programs do not know these locks, so they are only for show.
        "LOCK" => lock(root, request),
        "UNLOCK" => Ok(Response::new(204)),
        _ => Err(405),
    };
    answer.unwrap_or_else(Response::new)
}

/// Deletes what an upload that was cut short left behind.
pub fn clean_up(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PARTIAL) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The names between the slashes, after `/folder`.
fn names(path: &str) -> Result<Vec<String>, u16> {
    let rest = path.strip_prefix(PREFIX).ok_or(404_u16)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return Err(404);
    }
    rest.split('/')
        .filter(|name| !name.is_empty())
        .map(|name| decode(name).filter(|name| is_safe(name)).ok_or(403))
        .collect()
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%' {
            let digits = after.get(..2)?;
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
            rest = &after[2..];
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Whether Windows takes this as the plain name of one file. This leaves out
/// `..`, drive letters, hidden streams (`a:b`) and devices such as `CON`.
fn is_safe(name: &str) -> bool {
    const DEVICES: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];
    let base = name.split('.').next().unwrap_or_default().trim_end();
    let base = base.to_lowercase();
    let numbered = ["com", "lpt"].iter().any(|device| {
        base.strip_prefix(device)
            .is_some_and(|number| number.chars().count() == 1)
    });
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        && !name.ends_with(['.', ' '])
        && !name.to_lowercase().starts_with(PARTIAL)
        && !DEVICES.contains(&&*base)
        && !numbered
}

/// Whether Windows would act on a file or folder with this name as soon as
/// somebody looks at the folder it is in.
fn is_active(name: &str) -> bool {
    const FILES: [&str; 2] = ["desktop.ini", "autorun.inf"];
    const KINDS: [&str; 8] = [
        "lnk",
        "url",
        "scf",
        "pif",
        "website",
        "library-ms",
        "search-ms",
        "searchconnector-ms",
    ];
    let name = name.to_lowercase();
    let kind = name.rsplit_once('.').map_or("", |(_, kind)| kind);
    FILES.contains(&&*name) || KINDS.contains(&kind) || kind.starts_with('{')
}

/// The place of an existing file or folder. A link that somebody made in
/// Windows must not lead out of the shared folder.
fn existing(root: &Path, names: &[String]) -> Result<PathBuf, u16> {
    let root = root.canonicalize().map_err(status)?;
    let path = names
        .iter()
        .fold(root.clone(), |path, name| path.join(name));
    let real = path.canonicalize().map_err(status)?;
    if real.starts_with(&root) {
        Ok(path)
    } else {
        Err(403)
    }
}

/// The place for something new, inside a folder that exists.
fn target(root: &Path, names: &[String]) -> Result<PathBuf, u16> {
    let (name, folders) = names.split_last().ok_or(403_u16)?;
    if is_active(name) {
        return Err(403);
    }
    let folder = existing(root, folders).map_err(|error| if error == 404 { 409 } else { error })?;
    let path = folder.join(name);
    if path.symlink_metadata().is_ok() {
        existing(root, names)?;
    }
    Ok(path)
}

fn status(error: io::Error) -> u16 {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => 404,
        io::ErrorKind::StorageFull => 507,
        _ => 403,
    }
}

fn get(root: &Path, request: &Request) -> Answer {
    let path = existing(root, &names(&request.path)?)?;
    let details = fs::metadata(&path).map_err(status)?;
    if details.is_dir() {
        return Ok(Response::new(200));
    }
    let mut file = File::open(&path).map_err(status)?;
    let size = details.len();
    let (code, start, length) = match request.header("range") {
        Some(range) => match part(range, size) {
            Some((start, length)) => (206, start, length),
            None => {
                return Ok(Response::new(416).header("Content-Range", format!("bytes */{size}")));
            }
        },
        None => (200, 0, size),
    };
    file.seek(SeekFrom::Start(start)).map_err(status)?;
    let mut response = Response::new(code)
        .header("Content-Type", "application/octet-stream")
        .header("Accept-Ranges", "bytes")
        .header("ETag", tag(&details))
        .header("Last-Modified", http_date(modified(&details)));
    if code == 206 {
        let end = start + length - 1;
        response = response.header("Content-Range", format!("bytes {start}-{end}/{size}"));
    }
    response.content = Content::File(file, length);
    Ok(response)
}

/// The start and length that a header such as `bytes=0-99` asks for.
fn part(range: &str, size: u64) -> Option<(u64, u64)> {
    let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if first.is_empty() {
        let length: u64 = last.parse().ok()?;
        (size.saturating_sub(length), size)
    } else {
        let end = if last.is_empty() {
            size
        } else {
            last.parse::<u64>().ok()?.saturating_add(1).min(size)
        };
        (first.parse().ok()?, end)
    };
    (start < end).then(|| (start, end - start))
}

fn put(root: &Path, request: &Request, body: &mut impl Read) -> Answer {
    let path = target(root, &names(&request.path)?)?;
    let old = fs::metadata(&path).ok();
    if old.as_ref().is_some_and(Metadata::is_dir) {
        return Err(405);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let partial = root.join(format!("{PARTIAL}{}", uuid::Uuid::new_v4().simple()));
    let result = save(root, &partial, name.starts_with('.'), body)
        .and_then(|()| fs::rename(&partial, &path).map_err(status));
    if let Err(error) = result {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    let details = fs::metadata(&path).map_err(status)?;
    let code = if old.is_some() { 204 } else { 201 };
    Ok(Response::new(code).header("ETag", tag(&details)))
}

fn save(root: &Path, path: &Path, hidden: bool, body: &mut impl Read) -> Result<(), u16> {
    const CHECK_EVERY: usize = 64;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // macOS keeps its own notes in files that start with a dot.
    #[cfg(windows)]
    if hidden {
        use std::os::windows::fs::OpenOptionsExt;
        const HIDDEN: u32 = 2;
        options.attributes(HIDDEN);
    }
    #[cfg(not(windows))]
    let _ = hidden;
    let mut file = options.open(path).map_err(status)?;
    let mut buffer = vec![0; 256 * 1024];
    for round in 0_usize.. {
        if round.is_multiple_of(CHECK_EVERY)
            && host::free_disk_gb(root).is_some_and(|free| free < LEAST_FREE_GB)
        {
            return Err(507);
        }
        let count = body.read(&mut buffer).map_err(status)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).map_err(status)?;
    }
    drop(file);
    mark_as_foreign(path);
    Ok(())
}

/// Windows warns before it runs a file with this mark, as after a download.
/// Drives that cannot store it stay without the warning.
fn mark_as_foreign(path: &Path) {
    let mut mark = path.as_os_str().to_owned();
    mark.push(":Zone.Identifier");
    #[cfg(windows)]
    let _ = fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

fn delete(root: &Path, request: &Request) -> Answer {
    let names = names(&request.path)?;
    if names.is_empty() {
        return Err(403);
    }
    let path = existing(root, &names)?;
    let details = fs::symlink_metadata(&path).map_err(status)?;
    if details.is_symlink() {
        return Err(403);
    }
    if details.is_dir() {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    }
    .map_err(status)?;
    Ok(Response::new(204))
}

fn make_folder(root: &Path, request: &Request) -> Answer {
    let path = target(root, &names(&request.path)?)?;
    if path.exists() {
        return Err(405);
    }
    fs::create_dir(path).map_err(status)?;
    Ok(Response::new(201))
}

fn rename(root: &Path, request: &Request) -> Answer {
    let from = names(&request.path)?;
    if from.is_empty() {
        return Err(403);
    }
    let destination = request.header("destination").ok_or(403_u16)?;
    // It is a whole address. The host was checked with the request.
    let to = match destination.split_once("://") {
        Some((_, rest)) => rest.find('/').map(|slash| &rest[slash..]).ok_or(403_u16)?,
        None => destination,
    };
    let (from, to) = (existing(root, &from)?, target(root, &names(to)?)?);
    if fs::symlink_metadata(&from).map_err(status)?.is_symlink() {
        return Err(403);
    }
    let same = to.canonicalize().ok() == from.canonicalize().ok();
    let replaces = to.exists() && !same;
    if replaces {
        if request.header("overwrite") == Some("F") {
            return Err(412);
        }
        if to.is_dir() {
            // Only an empty folder, so a mistake cannot delete much.
            fs::remove_dir(&to).map_err(status)?;
        }
    }
    fs::rename(from, to).map_err(status)?;
    Ok(Response::new(if replaces { 204 } else { 201 }))
}

fn lock(root: &Path, request: &Request) -> Answer {
    let names = names(&request.path)?;
    if names.last().is_some_and(|name| is_active(name)) {
        return Err(403);
    }
    existing(root, &names)?;
    let token = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    let text = format!(
        "{XML}<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>\
         <D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope>\
         <D:depth>0</D:depth><D:timeout>Second-600</D:timeout>\
         <D:locktoken><D:href>{token}</D:href></D:locktoken>\
         </D:activelock></D:lockdiscovery></D:prop>"
    );
    Ok(Response::with(200, text)
        .header("Content-Type", XML_TYPE)
        .header("Lock-Token", format!("<{token}>")))
}

const XML: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n";
const XML_TYPE: &str = "application/xml; charset=utf-8";

fn list(root: &Path, request: &Request) -> Answer {
    let names = names(&request.path)?;
    let path = existing(root, &names)?;
    let details = fs::metadata(&path).map_err(status)?;
    let mut address = String::from(PREFIX);
    for name in &names {
        address += "/";
        address += &encode(name);
    }
    let mut text = format!("{XML}<D:multistatus xmlns:D=\"DAV:\">");
    // Some versions of macOS ask for the free space.
    let space = host::free_disk_gb(root).map(|free| free.saturating_sub(LEAST_FREE_GB) << 30);
    describe(&mut text, &address, &details, space);
    if details.is_dir() && request.header("depth") != Some("0") {
        for entry in fs::read_dir(&path)
            .map_err(status)?
            .flatten()
            .take(MOST_ENTRIES)
        {
            // Names that macOS could not use here anyway stay out, and so do links.
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Ok(details) = entry.metadata()
                && !details.is_symlink()
                && is_safe(&name)
            {
                describe(
                    &mut text,
                    &format!("{address}/{}", encode(&name)),
                    &details,
                    None,
                );
            }
        }
    }
    text += "</D:multistatus>";
    Ok(Response::with(207, text).header("Content-Type", XML_TYPE))
}

fn describe(text: &mut String, address: &str, details: &Metadata, space: Option<u64>) {
    let folder = details.is_dir();
    let slash = if folder { "/" } else { "" };
    *text += &format!("<D:response><D:href>{address}{slash}</D:href><D:propstat><D:prop>");
    if folder {
        *text += "<D:resourcetype><D:collection/></D:resourcetype>";
    } else {
        *text += &format!(
            "<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getetag>{}</D:getetag>",
            details.len(),
            tag(details).replace('"', "&quot;")
        );
    }
    if let Some(space) = space {
        *text += &format!(
            "<D:quota-available-bytes>{space}</D:quota-available-bytes>\
             <D:quota-used-bytes>0</D:quota-used-bytes>"
        );
    }
    let created = details.created().unwrap_or_else(|_| modified(details));
    *text += &format!(
        "<D:getlastmodified>{}</D:getlastmodified><D:creationdate>{}</D:creationdate>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        http_date(modified(details)),
        iso_date(created)
    );
}

fn encode(name: &str) -> String {
    let mut text = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            text.push(byte.into());
        } else {
            text += &format!("%{byte:02X}");
        }
    }
    text
}

fn modified(details: &Metadata) -> SystemTime {
    details.modified().unwrap_or(UNIX_EPOCH)
}

/// Changes whenever the file does.
fn tag(details: &Metadata) -> String {
    let time = modified(details)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("\"{:x}-{:x}\"", details.len(), time.as_nanos())
}

/// Year, month, day, hour, minute, second and day of the week in UTC.
fn date(time: SystemTime) -> [u64; 7] {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = seconds / 86400;
    // Counts from March, so the leap day comes last. An era has 400 years.
    let shifted = days + 719_468;
    let (era, day) = (shifted / 146_097, shifted % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    [
        year,
        month,
        day,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        (days + 4) % 7,
    ]
}

fn http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let [year, month, day, hour, minute, second, weekday] = date(time);
    let (weekday, month) = (DAYS[weekday as usize], MONTHS[month as usize - 1]);
    format!("{weekday}, {day:02} {month} {year} {hour:02}:{minute:02}:{second:02} GMT")
}

fn iso_date(time: SystemTime) -> String {
    let [year, month, day, hour, minute, second, _] = date(time);
    format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ask(root: &Path, head: &str, body: &str) -> (u16, String) {
        let text = format!("{}\r\n\r\n", head.replacen('\n', " HTTP/1.1\r\n", 1));
        let text = if head.contains('\n') {
            text
        } else {
            format!("{head} HTTP/1.1\r\n\r\n")
        };
        let request = Request::read(&mut text.as_bytes()).unwrap().unwrap();
        let response = answer(root, &request, &mut body.as_bytes());
        let status = response.status;
        let mut sent = Vec::new();
        response.send(&mut sent, false).unwrap();
        let sent = String::from_utf8(sent).unwrap();
        (status, sent.split_once("\r\n\r\n").unwrap().1.into())
    }

    #[test]
    fn works_like_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(ask(root, "PUT /folder/a%20b.txt", "hello").0, 201);
        assert_eq!(fs::read(root.join("a b.txt")).unwrap(), b"hello");
        assert_eq!(ask(root, "PUT /folder/a%20b.txt", "hello!").0, 204);
        assert_eq!(
            ask(root, "GET /folder/a%20b.txt", ""),
            (200, "hello!".into())
        );
        let part = "GET /folder/a%20b.txt\nRange: bytes=1-2";
        assert_eq!(ask(root, part, ""), (206, "el".into()));

        assert_eq!(ask(root, "MKCOL /folder/new", "").0, 201);
        assert_eq!(ask(root, "MKCOL /folder/new", "").0, 405);
        assert_eq!(ask(root, "PUT /folder/missing/a", "").0, 409);
        let rename = "MOVE /folder/a%20b.txt\nDestination: http://10.0.2.2:4458/folder/new/c%26d";
        assert_eq!(ask(root, rename, "").0, 201);
        let (status, text) = ask(root, "PROPFIND /folder/new/\nDepth: 1", "");
        assert_eq!(status, 207);
        assert!(
            text.contains("<D:href>/folder/new/c%26d</D:href>"),
            "{text}"
        );
        assert!(text.contains("<D:getcontentlength>6<"), "{text}");

        assert_eq!(ask(root, "LOCK /folder/new/c%26d", "").0, 200);
        assert_eq!(ask(root, "DELETE /folder/new", "").0, 204);
        assert_eq!(ask(root, "GET /folder/new", "").0, 404);
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn nothing_gets_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shared");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("secret"), "secret").unwrap();
        for path in [
            "/folder/../secret",
            "/folder/%2e%2e/secret",
            "/folder/..%5csecret",
            "/folder/..%2fsecret",
            "/folder/C:%5cWindows%5cwin.ini",
            "/folder/C%3a",
            "/folder/%5c%5cserver%5cshare",
            "/folder/a%3Astream",
            "/folder/nul",
            "/folder/CON.txt",
            "/folder/com1",
            "/folder/a.",
            "/folder/a%20",
            "/folder/a%00",
            "/folder/%ff",
            "/folder/%+1",
            "/folder/.potato-x",
            "/folderx",
            "/",
        ] {
            for method in ["GET", "PUT", "DELETE", "MKCOL", "PROPFIND", "LOCK"] {
                let (status, text) = ask(&root, &format!("{method} {path}"), "x");
                assert!(matches!(status, 403 | 404), "{method} {path}: {status}");
                assert!(!text.contains("secret"));
            }
        }
        fs::write(root.join("a"), "a").unwrap();
        let rename = "MOVE /folder/a\nDestination: http://x/folder/../b";
        assert_eq!(ask(&root, rename, "").0, 403);
        for method in ["DELETE", "PUT", "MKCOL"] {
            assert_eq!(ask(&root, &format!("{method} /folder/"), "").0, 403);
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn leaves_nothing_that_windows_opens_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "a").unwrap();
        for name in [
            "Desktop.ini",
            "a.LNK",
            "a.url",
            "a.library-ms",
            "a.%7B00000000%7D",
        ] {
            assert_eq!(
                ask(dir.path(), &format!("PUT /folder/{name}"), "x").0,
                403,
                "{name}"
            );
            assert_eq!(ask(dir.path(), &format!("MKCOL /folder/{name}"), "").0, 403);
            let rename = format!("MOVE /folder/a\nDestination: /folder/{name}");
            assert_eq!(ask(dir.path(), &rename, "").0, 403);
        }
        assert_eq!(ask(dir.path(), "PUT /folder/setup.exe", "x").0, 201);
        #[cfg(windows)]
        {
            let mark = fs::read_to_string(dir.path().join("setup.exe:Zone.Identifier")).unwrap();
            assert!(mark.contains("ZoneId=3"));
        }
    }

    #[test]
    fn a_broken_upload_changes_nothing() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::UnexpectedEof.into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "old").unwrap();
        let request = Request::read(&mut &b"PUT /folder/a HTTP/1.1\r\n\r\n"[..])
            .unwrap()
            .unwrap();
        assert_eq!(answer(dir.path(), &request, &mut Broken).status, 403);
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn writes_dates() {
        let time = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(http_date(time), "Thu, 29 Feb 2024 12:34:56 GMT");
        assert_eq!(iso_date(time), "2024-02-29T12:34:56Z");
        assert_eq!(iso_date(UNIX_EPOCH), "1970-01-01T00:00:00Z");
    }
}
