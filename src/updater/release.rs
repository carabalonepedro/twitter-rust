//! What a GitHub release means for this installation.

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

// Published by .github/workflows/release.yml
const PROGRAM: &str = "twitter-rust.exe";
const CHECKSUMS: &str = "SHA256SUMS.txt";

#[derive(Deserialize)]
pub struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    UpToDate,
    Update(Update),
}

#[derive(Debug, PartialEq)]
pub struct Update {
    pub version: String,
    pub program_url: String,
    pub checksums_url: String,
}

impl Release {
    pub fn decide(&self, current: &str) -> Result<Decision> {
        if parse_version(&self.tag_name)? <= parse_version(current)? {
            return Ok(Decision::UpToDate);
        }
        Ok(Decision::Update(Update {
            version: self.tag_name.clone(),
            program_url: self.url_of(PROGRAM)?,
            checksums_url: self.url_of(CHECKSUMS)?,
        }))
    }

    fn url_of(&self, name: &str) -> Result<String> {
        self.assets
            .iter()
            .find(|asset| asset.name.eq_ignore_ascii_case(name))
            .map(|asset| asset.browser_download_url.clone())
            .ok_or_else(|| anyhow!("a versão {} ainda não tem {name}", self.tag_name))
    }
}

/// `v1.2.3` is `[1, 2, 3]`. A pre-release suffix is ignored.
fn parse_version(text: &str) -> Result<[u32; 3]> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<u32> = core
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .with_context(|| format!("versão inválida: {text}"))?;
    parts
        .try_into()
        .map_err(|_| anyhow!("versão inválida: {text}"))
}

/// Checks a downloaded program against the release's checksums. This catches
/// damaged downloads, not a tampered release. See docs/adr/0003.
pub fn verify(program: &[u8], checksums: &[u8]) -> Result<()> {
    let checksums = std::str::from_utf8(checksums).context("soma de verificação ilegível")?;
    let expected = checksums
        .lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        // "*" marks binary mode in sha256sum's format
        .find(|(_, name)| name.trim().trim_start_matches('*') == PROGRAM)
        .map(|(sum, _)| sum)
        .ok_or_else(|| anyhow!("a versão não tem a soma de verificação de {PROGRAM}"))?;
    let actual: String = Sha256::digest(program)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) {
        bail!("o arquivo baixado está corrompido; tente de novo");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: name.to_string(),
                    browser_download_url: format!("https://example.test/{name}"),
                })
                .collect(),
        }
    }

    #[test]
    fn offers_only_newer_versions() {
        for (tag, newer) in [
            ("v1.1.0", false),
            ("v1.0.9", false),
            ("v1.1.1", true),
            ("v1.10.0", true),
            ("2.0.0-beta.1", true),
        ] {
            let decision = release(tag, &[PROGRAM, CHECKSUMS]).decide("1.1.0").unwrap();
            assert_eq!(decision != Decision::UpToDate, newer, "{tag}");
        }
    }

    #[test]
    fn an_incomplete_release_is_not_offered() {
        assert!(release("v2.0.0", &[PROGRAM]).decide("1.0.0").is_err());
        assert!(release("v2.0.0", &[CHECKSUMS]).decide("1.0.0").is_err());
        assert!(release("latest", &[PROGRAM, CHECKSUMS])
            .decide("1.0.0")
            .is_err());
    }

    #[test]
    fn verifies_the_format_the_workflow_writes() {
        // sha256("abc")
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let checksums = format!("{sum}  twitter-rust.exe\r\n");
        verify(b"abc", checksums.as_bytes()).unwrap();
        assert!(verify(b"abd", checksums.as_bytes()).is_err());
        assert!(verify(b"abc", format!("{sum}  other.exe").as_bytes()).is_err());
        assert!(verify(b"abc", b"").is_err());
    }
}
