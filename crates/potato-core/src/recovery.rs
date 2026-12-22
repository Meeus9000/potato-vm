//! Downloads macOS Recovery from Apple, the same system that a Mac loads when
//! it installs macOS over the internet.

use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use num_bigint::BigUint;
use sha2::{Digest, Sha256};

const SERVER: &str = "https://osrecovery.apple.com";
const AGENT: &str = "InternetRecovery/1.0";
/// The board of the Mac model that the bootloader reports. Apple answers with
/// the newest macOS for it.
const BOARD: &str = "Mac-CFF7D910A743CAAF";
const NO_SERIAL_NUMBER: &str = "00000000000000000";
const TIMEOUT: Duration = Duration::from_secs(30);
const MB: u64 = 1024 * 1024;

/// Apple's public key for recovery images, as built into Mac firmware.
const APPLE_KEY: &[u8] = b"C3E748CAD9CD384329E10E25A91E43E1A762FF529ADE578C935BDDF9B13F2179\
D4855E6FC89E9E29CA12517D17DFA1EDCE0BEBF0EA7B461FFE61D94E2BDF72C1\
96F89ACD3536B644064014DAE25A15DB6BB0852ECBD120916318D1CCDEA3C84C\
92ED743FC176D0BACA920D3FCF3158AFF731F88CE0623182A8ED67E650515F75\
745909F07D415F55FC15A35654D118C55A462D37A3ACDA08612F3F3F6571761E\
FCCBCC299AEE99B3A4FD6212CCFFF5EF37A2C334E871191F7E1C31960E010A54\
E86FA3F62E6D6905E1CD57732410A3EB0C6B4DEFDABE9F59BF1618758C751CD5\
6CEF851D1C0EAA1C558E37AC108DA9089863D20E2E7E4BF475EC66FE6B3EFDCF";
const APPLE_KEY_EXPONENT: u32 = 65537;
const SIGNATURE_SIZE: usize = 256;

const HEADER_SIZE: usize = 36;
const CHUNK_SIZE: usize = 36;

/// Downloads the recovery disk image to `target` and checks every part.
pub fn download(target: &Path, progress: &dyn Fn(String)) -> Result<()> {
    let agent = agent();
    let image = find(&agent).context("cannot ask Apple for macOS")?;

    let mut list = Vec::new();
    open(&agent, &image, "CU", "CT")?
        .take(MB)
        .read_to_end(&mut list)?;
    let chunks = chunks(&list)?;

    let total: u64 = chunks.iter().map(|chunk| u64::from(chunk.size)).sum();
    let mut source = open(&agent, &image, "AU", "AT")?;
    let mut file = BufWriter::new(
        File::create(target).with_context(|| format!("cannot create {}", target.display()))?,
    );
    let mut done = 0;
    let mut buffer = Vec::new();
    for chunk in chunks {
        progress(format!(
            "Downloading the installer from Apple: {} of {} MB",
            done / MB,
            total / MB
        ));
        buffer.clear();
        (&mut source)
            .take(chunk.size.into())
            .read_to_end(&mut buffer)
            .context("the download stopped; try again")?;
        ensure!(
            buffer.len() == chunk.size as usize && Sha256::digest(&buffer)[..] == chunk.hash,
            "the download is damaged; try again"
        );
        file.write_all(&buffer)
            .context("cannot save the download")?;
        done += u64::from(chunk.size);
    }
    file.flush().context("cannot save the download")
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(AGENT)
        .timeout_connect(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .build()
        .into()
}

type Answer = HashMap<String, String>;

fn find(agent: &ureq::Agent) -> Result<Answer> {
    let response = agent.get(SERVER).call()?;
    let session = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|cookie| cookie.to_str().ok()?.split(';').next())
        .find(|cookie| cookie.starts_with("session="))
        .context("Apple's server opened no session")?
        .to_owned();
    // The server wants random values here, not details about this PC.
    let request = format!(
        "cid={}\nsn={NO_SERIAL_NUMBER}\nbid={BOARD}\nk={}\nfg={}\nos=latest",
        random(16),
        random(64),
        random(64)
    );
    let text = agent
        .post(format!("{SERVER}/InstallationPayload/RecoveryImage"))
        .header("Cookie", session)
        .header("Content-Type", "text/plain")
        .send(request)?
        .body_mut()
        .read_to_string()?;
    Ok(text
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        .collect())
}

/// Opens a file from Apple's answer: `link` and `token` name its fields.
fn open(agent: &ureq::Agent, answer: &Answer, link: &str, token: &str) -> Result<impl Read> {
    let field = |name: &str| {
        answer
            .get(name)
            .with_context(|| format!("Apple's answer has no {name}"))
    };
    let response = agent
        .get(field(link)?)
        .header("Cookie", format!("AssetToken={}", field(token)?))
        .call()
        .context("cannot download macOS from Apple")?;
    Ok(response.into_body().into_reader())
}

fn random(length: usize) -> String {
    let mut text = String::new();
    while text.len() < length {
        text += &uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    }
    text.truncate(length);
    text
}

#[derive(Debug, PartialEq)]
struct Chunk {
    size: u32,
    hash: [u8; 32],
}

/// Reads the list of parts and their checksums, which Apple signs. The files
/// come over plain HTTP, so this signature is what proves their origin.
fn chunks(list: &[u8]) -> Result<Vec<Chunk>> {
    let body = signed_part(list)?;
    ensure!(
        verify(body, &list[body.len()..]),
        "the download is not signed by Apple"
    );
    Ok(body[HEADER_SIZE..]
        .as_chunks::<CHUNK_SIZE>()
        .0
        .iter()
        .map(|entry| {
            let (size, hash) = entry.split_at(4);
            Chunk {
                size: u32::from_le_bytes(size.try_into().expect("4 bytes")),
                hash: hash.try_into().expect("32 bytes"),
            }
        })
        .collect())
}

/// Everything before the signature.
fn signed_part(list: &[u8]) -> Result<&[u8]> {
    // Header: magic, header size, version, chunk method, signature method.
    const EXPECTED: [u8; 11] = *b"CNKL\x24\0\0\0\x01\x01\x01";
    if list.len() < HEADER_SIZE + SIGNATURE_SIZE || !list.starts_with(&EXPECTED) {
        bail!("Apple's list of checksums has an unknown format");
    }
    let number = |at: usize| u64::from_le_bytes(list[at..at + 8].try_into().expect("8 bytes"));
    let end = list.len() - SIGNATURE_SIZE;
    let size = (end - HEADER_SIZE) as u64;
    ensure!(
        size.is_multiple_of(CHUNK_SIZE as u64)
            && number(12) == size / CHUNK_SIZE as u64
            && number(20) == HEADER_SIZE as u64
            && number(28) == end as u64,
        "Apple's list of checksums is damaged"
    );
    Ok(&list[..end])
}

/// Checks an RSA signature (PKCS #1 v1.5 with SHA-256).
fn verify(data: &[u8], signature: &[u8]) -> bool {
    const SHA256_PREFIX: [u8; 19] = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let mut expected = vec![0xff; SIGNATURE_SIZE];
    expected[0] = 0;
    expected[1] = 1;
    let start = SIGNATURE_SIZE - 32 - SHA256_PREFIX.len();
    expected[start - 1] = 0;
    expected[start..start + SHA256_PREFIX.len()].copy_from_slice(&SHA256_PREFIX);
    expected[SIGNATURE_SIZE - 32..].copy_from_slice(&Sha256::digest(data));

    let key = BigUint::parse_bytes(APPLE_KEY, 16).expect("a valid number");
    // Apple stores the signature with its lowest byte first.
    let signature = BigUint::from_bytes_le(signature);
    signature < key
        && signature.modpow(&APPLE_KEY_EXPONENT.into(), &key) == BigUint::from_bytes_be(&expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(chunks: u64) -> Vec<u8> {
        let end = (HEADER_SIZE + CHUNK_SIZE * chunks as usize) as u64;
        let mut list = b"CNKL\x24\0\0\0\x01\x01\x01\0".to_vec();
        for number in [chunks, HEADER_SIZE as u64, end] {
            list.extend(number.to_le_bytes());
        }
        list.resize(end as usize + SIGNATURE_SIZE, 0);
        list
    }

    #[test]
    fn rejects_a_list_that_apple_did_not_sign() {
        let list = list(2);
        assert_eq!(signed_part(&list).unwrap().len(), 36 * 3);
        let error = chunks(&list).unwrap_err().to_string();
        assert!(error.contains("not signed by Apple"), "{error}");
    }

    #[test]
    fn rejects_a_damaged_list() {
        let good = list(2);
        assert!(chunks(&good[..good.len() - 1]).is_err());
        assert!(chunks(&good[..20]).is_err());
        let mut bad = good.clone();
        bad[12] = 9;
        assert!(signed_part(&bad).is_err());
    }

    /// Needs the internet: `cargo test -- --ignored`.
    #[test]
    #[ignore = "asks Apple's server"]
    fn accepts_apples_own_list() {
        let agent = agent();
        let image = find(&agent).unwrap();
        let mut list = Vec::new();
        open(&agent, &image, "CU", "CT")
            .unwrap()
            .read_to_end(&mut list)
            .unwrap();
        assert!(!chunks(&list).unwrap().is_empty());
        list[40] ^= 1;
        assert!(chunks(&list).is_err());
    }
}
