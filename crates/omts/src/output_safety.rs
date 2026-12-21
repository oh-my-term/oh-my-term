pub fn safe_json_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::safe_json_text;

    #[test]
    fn safe_json_text_escapes_html_significant_characters() {
        assert_eq!(
            safe_json_text(r#"<img src=x onerror="alert('xss')">&"#),
            "&lt;img src=x onerror=&quot;alert(&#39;xss&#39;)&quot;&gt;&amp;"
        );
    }

    #[test]
    fn safe_json_text_leaves_plain_text_unchanged() {
        assert_eq!(safe_json_text("device offline"), "device offline");
    }
}
