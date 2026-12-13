//! Fetching a release's package: into `<name>.part` first, picked up where
//! it broke off when a connection breaks (`Range`), and named `<name>` only
//! once its size and SHA-256 are what the release gives for it – the
//! `digest` GitHub took on upload and the `<name>.sha256` the release
//! workflow made; where both are there they must agree. A package without
//! either is not used. A download that fails or is cancelled leaves
//! nothing behind.

use std::fs::File;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::http::{self, Client, OCTETS};
use crate::release::sha256_in_file;
use crate::{Asset, Endpoint, Error, Package, Release};

/// Tries in a row that bring no byte further before it gives up.
const TRIES: u32 = 3;

/// Fetches `release`'s `package` into `folder` (made if missing) and
/// returns where it is. `step` is told how far it is – bytes done, of how
/// many – between the pieces that come; it may wait there (paused), and
/// stops the download by answering `true`.
pub fn download(endpoint: &Endpoint, release: &Release, package: Package, folder: &Path, step: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf, Error> {
    let name = package.file_name(release.version);
    let asset = release.asset(&name).ok_or_else(|| Error::Missing(format!("{name} is not in the release")))?;
    let client = Client::new(endpoint)?;
    client.run(async {
        let expected = expected_sha256(&client, release, asset).await?;
        std::fs::create_dir_all(folder)?;
        let target = folder.join(&name);
        let part = folder.join(format!("{name}.part"));
        match fetch(&client, asset, expected, &part, step).await {
            Ok(()) => {
                std::fs::rename(&part, &target).inspect_err(|_| {
                    let _ = std::fs::remove_file(&part);
                })?;
                Ok(target)
            }
            Err(err) => {
                let _ = std::fs::remove_file(&part);
                Err(err)
            }
        }
    })
}

/// The SHA-256 the package must have.
async fn expected_sha256(client: &Client<'_>, release: &Release, asset: &Asset) -> Result<[u8; 32], Error> {
    let from_file = match release.asset(&format!("{}.sha256", asset.name)) {
        Some(sums) => {
            let mut answer = client.get(&sums.url, OCTETS, 0).await?;
            let status = answer.response.status().as_u16();
            if status != 200 {
                return Err(Error::Status(status));
            }
            let text = http::read_all(answer.response.body_mut(), 4096).await?;
            Some(sha256_in_file(&text, &asset.name).ok_or_else(|| Error::Invalid(format!("{} names no checksum of it", sums.name)))?)
        }
        None => None,
    };
    match (asset.sha256, from_file) {
        (Some(github), Some(file)) if github != file => Err(Error::Mismatch(format!("the release's two checksums of {} differ", asset.name))),
        (Some(sha256), _) | (None, Some(sha256)) => Ok(sha256),
        (None, None) => Err(Error::Missing(format!("no checksum of {}", asset.name))),
    }
}

/// Into `part`, whole, checked.
async fn fetch(client: &Client<'_>, asset: &Asset, expected: [u8; 32], part: &Path, step: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), Error> {
    let mut file = File::create(part)?;
    let mut got = Got { file: &mut file, hash: Sha256::new(), done: 0, size: asset.size };
    let mut failed = 0;
    loop {
        if step(got.done, got.size) {
            return Err(Error::Cancelled);
        }
        let before = got.done;
        match receive(client, asset, &mut got, step).await {
            Ok(()) => break,
            // Broken off: on from where it came to – as long as each try
            // brings some further.
            Err(Error::Network(why)) => {
                failed = if got.done > before { 1 } else { failed + 1 };
                if failed >= TRIES {
                    return Err(Error::Network(why));
                }
            }
            Err(err) => return Err(err),
        }
    }
    if got.done != got.size {
        return Err(Error::Mismatch(format!("{} has {} bytes, not {}", asset.name, got.done, got.size)));
    }
    let hash: [u8; 32] = got.hash.finalize().into();
    if hash != expected {
        return Err(Error::Mismatch(format!("{} does not match its checksum", asset.name)));
    }
    file.sync_all()?;
    Ok(())
}

/// What has come so far.
struct Got<'f> {
    file: &'f mut File,
    hash: Sha256,
    done: u64,
    size: u64,
}

/// One request, from where `got` is, until the answer ends.
async fn receive(client: &Client<'_>, asset: &Asset, got: &mut Got<'_>, step: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), Error> {
    let mut answer = client.get(&asset.url, OCTETS, got.done).await?;
    let response = &mut answer.response;
    match response.status().as_u16() {
        206 if got.done > 0 && continues_at(response, got.done) => {}
        // The whole file (also where the rest was asked for): from the start.
        200 => {
            if got.done > 0 {
                got.file.set_len(0)?;
                got.file.seek(SeekFrom::Start(0))?;
                got.hash = Sha256::new();
                got.done = 0;
            }
        }
        status @ 500..=599 => return Err(Error::Network(format!("HTTP {status}"))),
        status => return Err(Error::Status(status)),
    }
    while let Some(data) = http::next_data(response.body_mut()).await? {
        if got.done + data.len() as u64 > got.size {
            return Err(Error::Mismatch(format!("{} is longer than {} bytes", asset.name, got.size)));
        }
        got.file.write_all(&data)?;
        got.hash.update(&data);
        got.done += data.len() as u64;
        if step(got.done, got.size) {
            return Err(Error::Cancelled);
        }
    }
    Ok(())
}

/// A partial answer that starts where asked: `Content-Range: bytes N-…`.
fn continues_at(response: &hyper::Response<hyper::body::Incoming>, from: u64) -> bool {
    response
        .headers()
        .get(hyper::header::CONTENT_RANGE)
        .and_then(|range| range.to_str().ok()?.strip_prefix("bytes ")?.split_once('-')?.0.parse::<u64>().ok())
        == Some(from)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use sha2::Sha256;

    use super::*;
    use crate::Version;
    use crate::test_server::{Gate, Reply, Server};

    const PACKAGE: Package = Package::WindowsZip;

    fn version() -> Version {
        Version::parse("2026.1213.1030").unwrap()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A package of `len` bytes on the server; the release names it with
    /// `digest` (GitHub's) and/or a `.sha256` file.
    struct Setup {
        server: Server,
        endpoint: Endpoint,
        release: Release,
        content: Vec<u8>,
        folder: PathBuf,
    }

    fn setup(test: &str, len: usize, digest: bool, file: bool) -> Setup {
        let server = Server::start(None);
        let content: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
        let name = PACKAGE.file_name(version());
        let sha = Sha256::digest(&content);
        let mut assets = vec![Asset { name: name.clone(), size: len as u64, url: format!("{}/download/{name}", server.base()), sha256: digest.then(|| sha.into()) }];
        if file {
            let line = format!("{}  {name}\n", hex(&sha));
            assets.push(Asset { name: format!("{name}.sha256"), size: line.len() as u64, url: format!("{}/download/{name}.sha256", server.base()), sha256: None });
            server.set(&format!("/download/{name}.sha256"), Reply::ok(line));
        }
        server.set(&format!("/download/{name}"), Reply::bytes(content.clone()).ranges());
        let folder = std::env::temp_dir().join(format!("platzwart-update-fetch-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let endpoint = Endpoint::local(&server.base(), None);
        Setup { server, endpoint, release: Release { version: version(), assets }, content, folder }
    }

    impl Setup {
        fn path(&self) -> String {
            format!("/download/{}", PACKAGE.file_name(version()))
        }

        fn download(&self, step: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf, Error> {
            download(&self.endpoint, &self.release, PACKAGE, &self.folder, step)
        }

        /// The files left in the folder.
        fn left(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.folder).map_or(Vec::new(), |dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect());
            names.sort();
            names
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    /// Fetched whole, checked by both checksums, named once whole; how far
    /// it is goes up to the size.
    #[test]
    fn fetched_and_checked() {
        let setup = setup("whole", 300_000, true, true);
        let mut seen = Vec::new();
        let path = setup.download(&mut |done, size| {
            seen.push((done, size));
            false
        });
        let path = path.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), setup.content);
        assert_eq!(setup.left(), [PACKAGE.file_name(version())], "no .part left");
        assert_eq!(seen.first(), Some(&(0, 300_000)));
        assert_eq!(seen.last(), Some(&(300_000, 300_000)));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    /// Either checksum alone is enough; none at all, and nothing is fetched.
    #[test]
    fn a_checksum_is_needed() {
        for (digest, file) in [(true, false), (false, true)] {
            let setup = setup(&format!("one-{digest}"), 1000, digest, file);
            assert!(setup.download(&mut |_, _| false).is_ok(), "digest {digest}, file {file}");
        }
        let setup = setup("none", 1000, false, false);
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Missing(_))));
        assert!(setup.server.requests().iter().all(|r| r.path != setup.path()), "the package not even asked for");
    }

    /// Not what the release says: refused, and nothing left behind.
    #[test]
    fn mismatches_leave_nothing() {
        // Another content than the checksums.
        let setup = setup("other", 5000, true, true);
        let mut other = setup.content.clone();
        other[4000] ^= 1;
        setup.server.set(&setup.path(), Reply::bytes(other));
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Mismatch(_))));
        assert!(setup.left().is_empty(), "{:?}", setup.left());
        // The two checksums disagree.
        let mut setup = self::setup("disagree", 5000, true, true);
        setup.release.assets[0].sha256 = Some([0; 32]);
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Mismatch(_))));
        // Shorter than the release says, sent as if whole.
        let setup = self::setup("short", 5000, true, false);
        setup.server.set(&setup.path(), Reply::bytes(setup.content[..4000].to_vec()));
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Mismatch(_))));
        assert!(setup.left().is_empty());
        // Longer.
        let setup = self::setup("long", 5000, true, false);
        setup.server.set(&setup.path(), Reply::bytes([setup.content.clone(), vec![0; 10]].concat()));
        let mut most = 0;
        let result = setup.download(&mut |done, _| {
            most = most.max(done);
            false
        });
        assert!(matches!(result, Err(Error::Mismatch(_))));
        assert!(most <= 5000, "never more written than the release says: {most}");
        assert!(setup.left().is_empty());
        // Not in the release at all.
        let mut setup = self::setup("missing", 5000, true, false);
        setup.release.assets.clear();
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Missing(_))));
    }

    /// The connection breaks off twice: each time the rest is asked for
    /// (`Range`) and the file comes out whole and right.
    #[test]
    fn broken_off_and_picked_up() {
        let setup = setup("resume", 200_000, true, true);
        let whole = Reply::bytes(setup.content.clone()).ranges();
        setup.server.set_turns(&setup.path(), vec![whole.clone().cut_after(70_000), whole.clone().cut_after(50_000), whole]);
        let path = setup.download(&mut |_, _| false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), setup.content);
        let ranges: Vec<Option<String>> = setup.server.requests().iter().filter(|r| r.path == setup.path()).map(|r| r.header("range")).collect();
        assert_eq!(ranges, [None, Some("bytes=70000-".into()), Some("bytes=120000-".into())]);
    }

    /// A server that ignores `Range` sends the whole file again: taken from
    /// the start, still right.
    #[test]
    fn whole_again_where_ranges_are_ignored() {
        let setup = setup("no-ranges", 100_000, true, false);
        let whole = Reply::bytes(setup.content.clone());
        setup.server.set_turns(&setup.path(), vec![whole.clone().cut_after(30_000), whole]);
        let path = setup.download(&mut |_, _| false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), setup.content);
    }

    /// Breaking off without getting further each time: it gives up after a
    /// few tries – and leaves nothing.
    #[test]
    fn gives_up() {
        let setup = setup("give-up", 100_000, true, false);
        setup.server.set(&setup.path(), Reply::bytes(setup.content.clone()).ranges().cut_after(0));
        assert!(matches!(setup.download(&mut |_, _| false), Err(Error::Network(_))));
        assert_eq!(setup.server.requests().iter().filter(|r| r.path == setup.path()).count(), TRIES as usize);
        assert!(setup.left().is_empty());
    }

    /// Cancelled midway: stops and leaves nothing.
    #[test]
    fn cancelled() {
        let setup = setup("cancel", 500_000, true, false);
        let result = setup.download(&mut |done, _| done > 100_000);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(setup.left().is_empty(), "{:?}", setup.left());
    }

    /// Paused (the step waits) while the server gives up on the connection:
    /// once resumed the rest is asked for, and the file is right.
    #[test]
    fn paused_while_the_connection_ends() {
        let setup = setup("pause", 400_000, true, false);
        let gate = Arc::new(Gate::default());
        let whole = Reply::bytes(setup.content.clone()).ranges();
        // The first answer: 16 000 bytes; once the download waits 16 000
        // more, and the connection ends (small enough for the sockets'
        // buffers to take while nobody reads).
        setup.server.set_turns(&setup.path(), vec![whole.clone().gated(16_000, &gate).cut_after(32_000), whole]);
        let paused = AtomicBool::new(false);
        let path = setup.download(&mut |done, _| {
            if done > 0 && !paused.swap(true, Ordering::SeqCst) {
                // Paused here, until the server has given up.
                gate.open();
                gate.wait_sent();
            }
            false
        });
        assert_eq!(std::fs::read(path.unwrap()).unwrap(), setup.content);
        assert!(paused.load(Ordering::SeqCst));
        let ranges: Vec<Option<String>> = setup.server.requests().iter().filter(|r| r.path == setup.path()).map(|r| r.header("range")).collect();
        assert_eq!(ranges, [None, Some("bytes=32000-".into())], "the rest asked for after the pause");
    }

    /// Over HTTPS, as from GitHub's storage.
    #[test]
    fn over_tls() {
        let mut setup = setup("tls", 50_000, true, false);
        let server = Server::start_tls();
        server.set(&setup.path(), Reply::bytes(setup.content.clone()));
        setup.release.assets[0].url = format!("{}{}", server.base(), setup.path());
        setup.endpoint = Endpoint::local(&server.base(), server.roots());
        let path = setup.download(&mut |_, _| false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), setup.content);
    }
}
