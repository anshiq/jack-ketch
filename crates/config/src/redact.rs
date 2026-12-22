use regex::Regex;

const MASK: &str = "***";

#[derive(Clone, Debug, Default)]
pub struct Redactor {
    patterns: Vec<Regex>,
    literals: Option<Regex>,
}

impl Redactor {
    pub fn new(patterns: &[String]) -> Self {
        Self { patterns: patterns.iter().filter_map(|pattern| Regex::new(pattern).ok()).collect(), literals: None }
    }

    pub fn with_literals(&self, literals: &[String]) -> Self {
        let escaped: Vec<String> = literals.iter().filter(|literal| !literal.is_empty()).map(|literal| regex::escape(literal)).collect();
        let literals = if escaped.is_empty() { self.literals.clone() } else { Regex::new(&escaped.join("|")).ok() };
        Self { patterns: self.patterns.clone(), literals }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty() && self.literals.is_none()
    }

    pub fn redact(&self, line: &str) -> String {
        if self.is_empty() {
            return line.to_owned();
        }
        let mut out = match &self.literals {
            Some(literals) => literals.replace_all(line, MASK).into_owned(),
            None => line.to_owned(),
        };
        for pattern in &self.patterns {
            out = pattern.replace_all(&out, MASK).into_owned();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_and_literals_are_masked() {
        let redactor = Redactor::new(&[r"Bearer \S+".into(), "(".into()]).with_literals(&["hunter2".into(), String::new(), "a.b".into()]);
        assert_eq!(redactor.redact("auth Bearer abc123 pw=hunter2 x=a.b y=axb"), "auth *** pw=*** x=*** y=axb");
    }

    #[test]
    fn empty_redactor_is_identity() {
        let redactor = Redactor::new(&[]);
        assert!(redactor.is_empty());
        assert_eq!(redactor.redact("unchanged"), "unchanged");
    }
}
