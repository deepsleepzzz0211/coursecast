//! Small text helpers shared by the HTTP-facing modules.

/// Tail of a response body for error messages: enough to identify the failure without
/// dumping a huge payload into logs. Bodies longer than `limit` characters keep the
/// last `limit` characters prefixed with `…`.
pub fn body_tail(body: &str, limit: usize) -> String {
    let body = body.trim();
    let count = body.chars().count();
    if count <= limit {
        body.to_string()
    } else {
        let tail: String = body.chars().skip(count - limit).collect();
        format!("…{tail}")
    }
}
