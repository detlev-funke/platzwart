//! A release as GitHub describes it (`/releases/latest`), and the package
//! of it for this system. The packages are those `.github/workflows/
//! release.yml` builds (see `packaging/`), each with its SHA-256 beside it
//! as `<package>.sha256`.

use serde::Deserialize;

use crate::{Error, Version};

/// A published release: its version and its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub assets: Vec<Asset>,
}

/// A file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
    /// The SHA-256 GitHub took of it on upload (`digest`), where it says.
    pub sha256: Option<[u8; 32]>,
}

#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
    /// "uploaded" once whole; an upload that broke off stays "starter".
    #[serde(default)]
    state: Option<String>,
}

impl Release {
    /// What `/releases/latest` answered; `None` for a draft or a
    /// pre-release (that endpoint gives neither, but should it ever).
    pub fn parse(json: &[u8]) -> Result<Option<Release>, Error> {
        let release: ReleaseJson = serde_json::from_slice(json).map_err(|e| Error::Invalid(format!("not a release: {e}")))?;
        if release.draft || release.prerelease {
            return Ok(None);
        }
        let version = Version::of_tag(&release.tag_name).ok_or_else(|| Error::Invalid(format!("not a version: {}", release.tag_name)))?;
        let assets = release
            .assets
            .into_iter()
            .filter(|asset| asset.state.as_deref().is_none_or(|state| state == "uploaded"))
            .map(|asset| Asset {
                sha256: asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).and_then(sha256_of_hex),
                name: asset.name,
                size: asset.size,
                url: asset.browser_download_url,
            })
            .collect();
        Ok(Some(Release { version, assets }))
    }

    /// The file named so.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// The kinds of package a release has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    /// `platzwart.exe` and the texts, in a folder of their own.
    WindowsZip,
    /// `Platzwart.app` (Apple Silicon and Intel) on a disk image.
    MacDmg,
    /// `platzwart` and the texts, in a folder of their own.
    LinuxTarGz,
    /// For Debian and Ubuntu: installed by the system.
    LinuxDeb,
}

impl Package {
    /// The file's name in the release of `version`.
    pub fn file_name(self, version: Version) -> String {
        match self {
            Package::WindowsZip => format!("Platzwart-{version}-windows-x64.zip"),
            Package::MacDmg => format!("Platzwart-{version}-macos-universal.dmg"),
            Package::LinuxTarGz => format!("Platzwart-{version}-linux-x64.tar.gz"),
            Package::LinuxDeb => format!("Platzwart-{version}-linux-x64.deb"),
        }
    }
}

/// 64 hex digits as 32 bytes.
pub(crate) fn sha256_of_hex(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0; 32];
    for (byte, pair) in out.iter_mut().zip(hex.chunks(2)) {
        let digit = |b: u8| (b as char).to_digit(16);
        *byte = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
    }
    Some(out)
}

/// The SHA-256 of `name` in a checksum file as `sha256sum` and `shasum`
/// write it: `<64 hex digits>  <name>` (` *<name>` in binary mode).
pub(crate) fn sha256_in_file(text: &[u8], name: &str) -> Option<[u8; 32]> {
    let text = std::str::from_utf8(text).ok()?;
    text.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start();
        (file.strip_prefix('*').unwrap_or(file).trim_end() == name).then(|| sha256_of_hex(hash)).flatten()
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// As `/releases/latest` answered for v2026.1211.2325 (shortened).
    pub(crate) fn json(tag: &str, assets: &[(&str, u64, Option<&str>)]) -> String {
        let assets: Vec<String> = assets
            .iter()
            .map(|(name, size, digest)| {
                let digest = digest.map_or("null".to_string(), |d| format!("\"sha256:{d}\""));
                format!(
                    r#"{{"url":"https://api.github.com/x","name":"{name}","label":"","content_type":"application/octet-stream","state":"uploaded","size":{size},"digest":{digest},"download_count":3,"browser_download_url":"https://github.com/detlev-funke/platzwart/releases/download/{tag}/{name}"}}"#
                )
            })
            .collect();
        format!(
            r#"{{"url":"https://api.github.com/x","html_url":"https://github.com/detlev-funke/platzwart/releases/tag/{tag}","tag_name":"{tag}","name":"Platzwart","draft":false,"prerelease":false,"published_at":"2026-12-12T08:00:00Z","assets":[{}],"body":"Added: things"}}"#,
            assets.join(",")
        )
    }

    const HASH: &str = "6181b3dd80339964438dbe6946682c3eb89acf604cdc26ab712b3b19e6c49467";

    #[test]
    fn a_release_read() {
        let text = json("v2026.1213.1030", &[("Platzwart-2026.1213.1030-windows-x64.zip", 18711568, Some(HASH)), ("Platzwart-2026.1213.1030-windows-x64.zip.sha256", 107, None)]);
        let release = Release::parse(text.as_bytes()).unwrap().unwrap();
        assert_eq!(release.version, Version::parse("2026.1213.1030").unwrap());
        let zip = release.asset("Platzwart-2026.1213.1030-windows-x64.zip").unwrap();
        assert_eq!(zip.size, 18711568);
        assert_eq!(zip.url, "https://github.com/detlev-funke/platzwart/releases/download/v2026.1213.1030/Platzwart-2026.1213.1030-windows-x64.zip");
        assert_eq!(zip.sha256.unwrap()[..3], [0x61, 0x81, 0xb3]);
        assert_eq!(release.asset("Platzwart-2026.1213.1030-windows-x64.zip.sha256").unwrap().sha256, None);
    }

    #[test]
    fn drafts_pre_releases_and_broken_uploads_are_left_out() {
        let text = json("v2026.1213.1030", &[]);
        assert!(Release::parse(text.replace("\"draft\":false", "\"draft\":true").as_bytes()).unwrap().is_none());
        assert!(Release::parse(text.replace("\"prerelease\":false", "\"prerelease\":true").as_bytes()).unwrap().is_none());
        let text = json("v2026.1213.1030", &[("a.zip", 1, None)]).replace("\"uploaded\"", "\"starter\"");
        assert!(Release::parse(text.as_bytes()).unwrap().unwrap().assets.is_empty(), "an upload that broke off");
    }

    #[test]
    fn what_is_not_a_release() {
        assert!(matches!(Release::parse(b"<html>"), Err(Error::Invalid(_))));
        assert!(matches!(Release::parse(br#"{"message":"Not Found"}"#), Err(Error::Invalid(_))));
        assert!(matches!(Release::parse(json("nightly", &[]).as_bytes()), Err(Error::Invalid(_))));
    }

    #[test]
    fn package_names_as_the_workflow_makes_them() {
        let v = Version::parse("2026.105.930").unwrap();
        assert_eq!(Package::WindowsZip.file_name(v), "Platzwart-2026.105.930-windows-x64.zip");
        assert_eq!(Package::MacDmg.file_name(v), "Platzwart-2026.105.930-macos-universal.dmg");
        assert_eq!(Package::LinuxTarGz.file_name(v), "Platzwart-2026.105.930-linux-x64.tar.gz");
        assert_eq!(Package::LinuxDeb.file_name(v), "Platzwart-2026.105.930-linux-x64.deb");
        // packaging/*: the same names.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
        let script = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        assert!(script("windows/package.ps1").contains("$name = \"Platzwart-$version-windows-x64\""));
        assert!(script("macos/package.sh").contains("name=\"Platzwart-$version-macos-universal\""));
        let linux = script("linux/package.sh");
        assert!(linux.contains("name=\"Platzwart-$version-linux-x64\"") && linux.contains("$name.tar.gz") && linux.contains("$name.deb"));
    }

    #[test]
    fn checksum_files() {
        let name = "Platzwart-2026.1213.1030-windows-x64.zip";
        let hash = sha256_of_hex(HASH).unwrap();
        assert_eq!(sha256_in_file(format!("{HASH}  {name}\n").as_bytes(), name), Some(hash), "sha256sum / Windows");
        assert_eq!(sha256_in_file(format!("{HASH} *{name}\r\n").as_bytes(), name), Some(hash), "binary mode");
        assert_eq!(sha256_in_file(format!("{HASH}  other.zip\n").as_bytes(), name), None, "another file's");
        assert_eq!(sha256_in_file(format!("{}  {name}\n", &HASH[1..]).as_bytes(), name), None, "too short");
        assert_eq!(sha256_of_hex(&HASH.replace('6', "g")), None);
        assert_eq!(sha256_of_hex(&HASH.to_uppercase()), Some(hash));
    }
}
