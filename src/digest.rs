//! HTTP Digest auth (RFC 2617, MD5, qop=auth) toi thieu.

use crate::now_ms;

#[derive(Clone, Default)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub qop: bool,
    nc: u32,
}

fn md5hex(s: &str) -> String {
    format!("{:x}", md5::compute(s.as_bytes()))
}

/// Phan tich `Digest realm="..", nonce="..", qop="auth", ...`
pub fn parse_challenge(h: &str) -> Option<Challenge> {
    let h = h.trim();
    let rest = h.get(..6).filter(|p| p.eq_ignore_ascii_case("digest"))?;
    let rest = &h[rest.len()..];
    let mut c = Challenge::default();
    let b: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == ' ' || b[i] == ',') {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != '=' {
            i += 1;
        }
        let key: String = b[ks..i].iter().collect::<String>().trim().to_lowercase();
        i += 1;
        let mut val = String::new();
        if i < b.len() && b[i] == '"' {
            i += 1;
            while i < b.len() && b[i] != '"' {
                val.push(b[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < b.len() && b[i] != ',' {
                val.push(b[i]);
                i += 1;
            }
        }
        match key.as_str() {
            "realm" => c.realm = val,
            "nonce" => c.nonce = val,
            "opaque" => c.opaque = Some(val),
            "qop" => c.qop = val.split(',').any(|q| q.trim() == "auth"),
            _ => {}
        }
    }
    (!c.nonce.is_empty()).then_some(c)
}

impl Challenge {
    /// Gia tri header Authorization cho `GET uri`. Tang nc de dung lai nonce.
    pub fn authorize(&mut self, user: &str, pass: &str, uri: &str) -> String {
        self.authorize_for("GET", user, pass, uri)
    }

    /// Nhu `authorize` nhung cho phuong thuc bat ky (RTSP: DESCRIBE, SETUP, PLAY...).
    pub fn authorize_for(&mut self, method: &str, user: &str, pass: &str, uri: &str) -> String {
        self.nc += 1;
        let nc = format!("{:08x}", self.nc);
        let cnonce = format!("{:016x}", now_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let ha1 = md5hex(&format!("{user}:{}:{pass}", self.realm));
        let ha2 = md5hex(&format!("{method}:{uri}"));
        let response = if self.qop {
            md5hex(&format!("{ha1}:{}:{nc}:{cnonce}:auth:{ha2}", self.nonce))
        } else {
            md5hex(&format!("{ha1}:{}:{ha2}", self.nonce))
        };
        let mut h = format!(
            "Digest username=\"{user}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\"",
            self.realm, self.nonce
        );
        if self.qop {
            h += &format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\"");
        }
        if let Some(o) = &self.opaque {
            h += &format!(", opaque=\"{o}\"");
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2617_example() {
        // Vi du trong RFC 2617 muc 3.5 (cnonce co dinh nen tinh truc tiep)
        let ha1 = md5hex("Mufasa:testrealm@host.com:Circle Of Life");
        let ha2 = md5hex("GET:/dir/index.html");
        let r = md5hex(&format!(
            "{ha1}:dcd98b7102dd2f0e8b11d0f600bfb0c093:00000001:0a4f113b:auth:{ha2}"
        ));
        assert_eq!(r, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn parse() {
        let c = parse_challenge(
            "Digest realm=\"Login to X\", qop=\"auth\", nonce=\"abc\", opaque=\"zz\"",
        )
        .unwrap();
        assert_eq!(c.realm, "Login to X");
        assert_eq!(c.nonce, "abc");
        assert!(c.qop);
    }
}
