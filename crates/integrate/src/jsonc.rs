use serde_json::Value;

use crate::entry::Node;

#[derive(Clone, Debug)]
struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    comma: Option<usize>,
    object: Option<Obj>,
}

#[derive(Clone, Debug)]
struct Obj {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

struct Parser<'a> {
    bytes: &'a [u8],
}

impl Parser<'_> {
    fn skip(&self, mut i: usize) -> usize {
        loop {
            while i < self.bytes.len() && self.bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if self.bytes[i..].starts_with(b"//") {
                while i < self.bytes.len() && self.bytes[i] != b'\n' {
                    i += 1;
                }
            } else if self.bytes[i..].starts_with(b"/*") {
                i += 2;
                while i < self.bytes.len() && !self.bytes[i..].starts_with(b"*/") {
                    i += 1;
                }
                i = (i + 2).min(self.bytes.len());
            } else {
                return i;
            }
        }
    }

    fn string(&self, start: usize) -> Result<usize, String> {
        let mut i = start + 1;
        while i < self.bytes.len() {
            match self.bytes[i] {
                b'\\' => i += 2,
                b'"' => return Ok(i + 1),
                _ => i += 1,
            }
        }
        Err(format!("unterminated string at byte {start}"))
    }

    fn value(&self, start: usize) -> Result<(usize, Option<Obj>), String> {
        match self.bytes.get(start) {
            Some(b'{') => self.object(start).map(|o| (o.close + 1, Some(o))),
            Some(b'[') => self.array(start).map(|end| (end, None)),
            Some(b'"') => self.string(start).map(|end| (end, None)),
            Some(_) => {
                let mut i = start;
                while i < self.bytes.len() && !b",]} \t\r\n/".contains(&self.bytes[i]) {
                    i += 1;
                }
                if i == start { Err(format!("unexpected character at byte {start}")) } else { Ok((i, None)) }
            }
            None => Err("unexpected end of input".into()),
        }
    }

    fn array(&self, open: usize) -> Result<usize, String> {
        let mut i = self.skip(open + 1);
        loop {
            match self.bytes.get(i) {
                Some(b']') => return Ok(i + 1),
                None => return Err("unterminated array".into()),
                _ => {}
            }
            let (end, _) = self.value(i)?;
            i = self.skip(end);
            match self.bytes.get(i) {
                Some(b',') => i = self.skip(i + 1),
                Some(b']') => return Ok(i + 1),
                _ => return Err(format!("expected , or ] at byte {i}")),
            }
        }
    }

    fn object(&self, open: usize) -> Result<Obj, String> {
        let mut members = Vec::new();
        let mut i = self.skip(open + 1);
        loop {
            match self.bytes.get(i) {
                Some(b'}') => return Ok(Obj { open, close: i, members }),
                Some(b'"') => {}
                _ => return Err(format!("expected a key or }} at byte {i}")),
            }
            let key_end = self.string(i)?;
            let key: String = serde_json::from_slice(&self.bytes[i..key_end]).map_err(|err| err.to_string())?;
            let colon = self.skip(key_end);
            if self.bytes.get(colon) != Some(&b':') {
                return Err(format!("expected : at byte {colon}"));
            }
            let value_start = self.skip(colon + 1);
            let (value_end, object) = self.value(value_start)?;
            let mut member = Member { key, key_start: i, value_start, value_end, comma: None, object };
            i = self.skip(value_end);
            match self.bytes.get(i) {
                Some(b',') => {
                    member.comma = Some(i);
                    members.push(member);
                    i = self.skip(i + 1);
                }
                Some(b'}') => {
                    members.push(member);
                    return Ok(Obj { open, close: i, members });
                }
                _ => return Err(format!("expected , or }} at byte {i}")),
            }
        }
    }
}

pub fn standardize(text: &str) -> String {
    let bytes = text.as_bytes();
    let parser = Parser { bytes };
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let end = parser.string(i).unwrap_or(bytes.len());
                out.extend_from_slice(&bytes[i..end]);
                i = end;
            }
            b'/' if bytes[i..].starts_with(b"//") || bytes[i..].starts_with(b"/*") => {
                let next = parser.skip(i);
                out.extend(bytes[i..next].iter().filter(|b| **b == b'\n'));
                i = next;
            }
            b',' => {
                let next = parser.skip(i + 1);
                if !matches!(bytes.get(next), Some(b'}' | b']')) {
                    out.push(b',');
                }
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn indent_unit(text: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.len() == line.len() {
            continue;
        }
        let lead = &line[..line.len() - trimmed.len()];
        if lead.starts_with('\t') {
            return "\t".into();
        }
        if (2..=8).contains(&lead.len()) {
            return lead.to_owned();
        }
    }
    "  ".into()
}

pub struct Doc {
    text: String,
    unit: String,
}

fn line_indent(text: &str, at: usize) -> Option<&str> {
    let line_start = text[..at].rfind('\n')? + 1;
    let lead = &text[line_start..at];
    lead.chars().all(|c| c == ' ' || c == '\t').then_some(lead)
}

impl Doc {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = if text.trim().is_empty() { "{}\n".to_owned() } else { text.to_owned() };
        let doc = Self { unit: indent_unit(&text), text };
        doc.root()?;
        Ok(doc)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn root(&self) -> Result<Obj, String> {
        let parser = Parser { bytes: self.text.as_bytes() };
        let start = parser.skip(0);
        if self.text.as_bytes().get(start) != Some(&b'{') {
            return Err("not valid JSON/JSONC: top level must be a JSON object".into());
        }
        parser.object(start).map_err(|err| format!("not valid JSON/JSONC: {err}"))
    }

    fn walk(&self, path: &[String]) -> Result<(Obj, usize), String> {
        let mut obj = self.root()?;
        for (depth, key) in path.iter().enumerate() {
            let Some(member) = obj.members.iter().find(|m| &m.key == key) else { return Ok((obj, depth)) };
            match &member.object {
                Some(child) => obj = child.clone(),
                None => return Err(format!("{:?} is not a JSON object", path[..=depth].join("."))),
            }
        }
        Ok((obj, path.len()))
    }

    pub fn get(&self, path: &[String], name: &str) -> Result<Option<Value>, String> {
        let (obj, depth) = self.walk(path)?;
        if depth < path.len() {
            return Ok(None);
        }
        let Some(member) = obj.members.iter().find(|m| m.key == name) else { return Ok(None) };
        let raw = standardize(&self.text[member.value_start..member.value_end]);
        serde_json::from_str(&raw).map(Some).map_err(|err| err.to_string())
    }

    fn member_indent(&self, obj: &Obj, depth: usize) -> String {
        obj.members.first().and_then(|m| line_indent(&self.text, m.key_start)).map_or_else(|| self.unit.repeat(depth), str::to_owned)
    }

    fn append(&mut self, obj: &Obj, name: &str, node: &Node, depth: usize) {
        let indent = self.member_indent(obj, depth);
        let member = format!("{}: {}", Value::String(name.to_owned()), node.pretty(&indent, &self.unit));
        if obj.members.is_empty() {
            let region = &self.text[obj.open + 1..obj.close];
            if region.trim().is_empty() {
                let closing = indent.strip_suffix(self.unit.as_str()).unwrap_or("").to_owned();
                self.text.replace_range(obj.open + 1..obj.close, &format!("\n{indent}{member}\n{closing}"));
            } else {
                let at = obj.open + 1 + region.trim_end().len();
                self.text.insert_str(at, &format!("\n{indent}{member}"));
            }
            return;
        }
        let at = obj.open + 1 + self.text[obj.open + 1..obj.close].trim_end().len();
        self.text.insert_str(at, &format!("\n{indent}{member}"));
        if let Some(last) = obj.members.last()
            && last.comma.is_none()
        {
            self.text.insert(last.value_end, ',');
        }
    }

    pub fn upsert(&mut self, path: &[String], name: &str, node: &Node) -> Result<bool, String> {
        let (obj, depth) = self.walk(path)?;
        if depth < path.len() {
            let mut inner = Node::Object(vec![(name.to_owned(), node.clone())]);
            for key in path[depth + 1..].iter().rev() {
                inner = Node::Object(vec![(key.clone(), inner)]);
            }
            self.append(&obj, &path[depth], &inner, depth + 1);
            return Ok(true);
        }
        let Some(member) = obj.members.iter().find(|m| m.key == name) else {
            self.append(&obj, name, node, depth + 1);
            return Ok(true);
        };
        let current: Option<Value> = serde_json::from_str(&standardize(&self.text[member.value_start..member.value_end])).ok();
        if current.as_ref() == Some(&node.to_value()) {
            return Ok(false);
        }
        let indent = line_indent(&self.text, member.key_start).map_or_else(|| self.unit.repeat(depth + 1), str::to_owned);
        let value = node.pretty(&indent, &self.unit);
        self.text.replace_range(member.value_start..member.value_end, &value);
        Ok(true)
    }

    fn drop_member(&mut self, obj: &Obj, index: usize) {
        let member = &obj.members[index];
        let start = match line_indent(&self.text, member.key_start) {
            Some(lead) => member.key_start - lead.len() - 1,
            None => member.key_start,
        };
        let end = member.comma.map_or(member.value_end, |c| c + 1);
        let previous_comma = (member.comma.is_none() && index > 0).then(|| obj.members[index - 1].comma).flatten();
        self.text.replace_range(start..end, "");
        if let Some(comma) = previous_comma {
            self.text.remove(comma);
        }
    }

    pub fn remove(&mut self, path: &[String], name: &str) -> Result<bool, String> {
        let (obj, depth) = self.walk(path)?;
        if depth < path.len() {
            return Ok(false);
        }
        let Some(index) = obj.members.iter().position(|m| m.key == name) else { return Ok(false) };
        let emptied = obj.members.len() == 1;
        self.drop_member(&obj, index);
        if emptied && let Some((last, parent_path)) = path.split_last() {
            let (parent, parent_depth) = self.walk(parent_path)?;
            if parent_depth == parent_path.len()
                && let Some(index) = parent.members.iter().position(|m| &m.key == last)
            {
                self.drop_member(&parent, index);
            }
        }
        Ok(true)
    }
}
