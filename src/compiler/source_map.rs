//! Source Map v3 (VLQ Base64) generator mapping compiled JS back to `.lynrs` source positions.
//! Disabled in production builds/responses (H-02).

use crate::json::Json;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    pub file: String,
    pub source_file: String,
    pub mappings: Vec<(usize, usize, usize, usize)>, // (gen_line, gen_col, src_line, src_col) 0-indexed
}

impl SourceMap {
    pub fn new(file: impl Into<String>, source_file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            source_file: source_file.into(),
            mappings: Vec::new(),
        }
    }

    pub fn add(&mut self, gen_line: usize, gen_col: usize, src_line: usize, src_col: usize) {
        self.mappings.push((gen_line, gen_col, src_line, src_col));
    }

    pub fn encode_mappings(&self) -> String {
        let mut sorted = self.mappings.clone();
        sorted.sort_by_key(|m| (m.0, m.1));
        let mut out = String::new();
        let mut cur_gen_line = 0usize;
        let mut prev_gen_col = 0isize;
        let mut prev_src_line = 0isize;
        let mut prev_src_col = 0isize;
        let mut first_in_line = true;

        for (gl, gc, sl, sc) in sorted {
            while cur_gen_line < gl {
                out.push(';');
                cur_gen_line += 1;
                prev_gen_col = 0;
                first_in_line = true;
            }
            if !first_in_line {
                out.push(',');
            }
            first_in_line = false;
            vlq_encode(&mut out, gc as isize - prev_gen_col);
            vlq_encode(&mut out, 0); // source index 0
            vlq_encode(&mut out, sl as isize - prev_src_line);
            vlq_encode(&mut out, sc as isize - prev_src_col);
            prev_gen_col = gc as isize;
            prev_src_line = sl as isize;
            prev_src_col = sc as isize;
        }
        out
    }

    pub fn to_json(&self) -> String {
        let mut obj = Json::object();
        obj.insert("version", Json::Int(3));
        obj.insert("file", Json::from(self.file.as_str()));
        obj.insert("sources", Json::Array(vec![Json::from(self.source_file.as_str())]));
        obj.insert("names", Json::Array(vec![]));
        obj.insert("mappings", Json::from(self.encode_mappings()));
        obj.to_json_string()
    }
}

fn vlq_encode(out: &mut String, value: isize) {
    let mut vlq: usize = if value < 0 {
        ((-value as usize) << 1) | 1
    } else {
        (value as usize) << 1
    };
    loop {
        let mut digit = vlq & 0x1f;
        vlq >>= 5;
        if vlq > 0 {
            digit |= 0x20;
        }
        out.push(B64[digit] as char);
        if vlq == 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_sourcemap_v3() {
        let mut sm = SourceMap::new("index.js", "ui/pages/index.lynrs");
        sm.add(0, 0, 5, 4);
        sm.add(1, 2, 10, 8);
        let json = sm.to_json();
        let parsed = Json::parse(&json).unwrap();
        assert_eq!(parsed.get("version").and_then(Json::as_i64), Some(3));
        assert!(!parsed.get("mappings").and_then(Json::as_str).unwrap().is_empty());
    }
}
