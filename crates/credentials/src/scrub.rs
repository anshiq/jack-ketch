use std::collections::{BTreeMap, HashSet};

use aho_corasick::{AhoCorasick, MatchKind};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

use crate::escape::{html_safe_json_escape, json_escape, path_escape, query_escape};

const MIN_SCRUB_LEN: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Secret {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Debug, Default)]
pub struct Scrubber {
    matcher: Option<AhoCorasick>,
    labels: Vec<String>,
    literals: Vec<String>,
}

pub fn variants(value: &str) -> Vec<String> {
    if value.len() < MIN_SCRUB_LEN {
        return Vec::new();
    }
    let once = json_escape(value);
    let candidates = [
        value.to_owned(),
        query_escape(value),
        path_escape(value),
        STANDARD.encode(value),
        STANDARD_NO_PAD.encode(value),
        URL_SAFE.encode(value),
        URL_SAFE_NO_PAD.encode(value),
        html_safe_json_escape(value),
        json_escape(&once),
        once,
    ];
    let mut seen = HashSet::new();
    candidates.into_iter().filter(|candidate| candidate.len() >= MIN_SCRUB_LEN && seen.insert(candidate.clone())).collect()
}

impl Scrubber {
    pub fn new(secrets: &[Secret]) -> Self {
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        for secret in secrets {
            let label = format!("[credential:{}]", secret.label);
            for variant in variants(&secret.value) {
                if seen.insert(variant.clone()) {
                    pairs.push((variant, label.clone()));
                }
            }
        }
        if pairs.is_empty() {
            return Self::default();
        }
        pairs.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
        let literals: Vec<String> = pairs.iter().map(|(old, _)| old.clone()).collect();
        let matcher = AhoCorasick::builder().match_kind(MatchKind::LeftmostFirst).build(&literals).ok();
        Self { matcher, labels: pairs.into_iter().map(|(_, label)| label).collect(), literals }
    }

    pub fn is_empty(&self) -> bool {
        self.matcher.is_none()
    }

    pub fn scrub(&self, text: &str) -> String {
        match &self.matcher {
            Some(matcher) if !text.is_empty() => matcher.replace_all(text, &self.labels),
            _ => text.to_owned(),
        }
    }

    pub fn scrub_map(&self, map: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        map.iter().map(|(key, value)| (key.clone(), self.scrub(value))).collect()
    }

    pub fn literals(&self) -> &[String] {
        &self.literals
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_encoded_forms_longest_first() {
        let scrubber = Scrubber::new(&[
            Secret { label: "api.token".into(), value: "s3cr3t/token".into() },
            Secret { label: "api.short".into(), value: "s3cr3t".into() },
            Secret { label: "tiny".into(), value: "abc".into() },
        ]);
        assert_eq!(scrubber.scrub("auth=s3cr3t/token"), "auth=[credential:api.token]");
        assert_eq!(scrubber.scrub("q=s3cr3t%2Ftoken and s3cr3t"), "q=[credential:api.token] and [credential:api.short]");
        assert_eq!(scrubber.scrub(&STANDARD.encode("s3cr3t/token")), "[credential:api.token]");
        assert_eq!(scrubber.scrub("abc"), "abc");
        assert!(Scrubber::new(&[]).is_empty());
        assert_eq!(Scrubber::default().scrub("x"), "x");
    }
}
