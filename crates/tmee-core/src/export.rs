//! Meetings as text files.

/// A summary's Markdown with its citation links as plain times: `[10:02](tmee://cite/3)` is
/// `10:02`.
pub fn plain_citations(body: &str) -> String {
    const LINK: &str = "](tmee://cite/";
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find(LINK) {
        let end = rest[at..].find(')').map(|e| at + e + 1);
        let (Some(open), Some(end)) = (rest[..at].rfind('['), end) else {
            out.push_str(&rest[..at + LINK.len()]);
            rest = &rest[at + LINK.len()..];
            continue;
        };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..at]);
        rest = &rest[end..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_become_times() {
        assert_eq!(plain_citations("- moved [10:02](tmee://cite/3) [1:00:05](tmee://cite/40)\n- [x](y)"), "- moved 10:02 1:00:05\n- [x](y)");
        assert_eq!(plain_citations("](tmee://cite/"), "](tmee://cite/");
        assert_eq!(plain_citations(""), "");
    }
}
