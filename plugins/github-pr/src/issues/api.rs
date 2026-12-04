//! Reading what `gh api --include` prints: the status line and headers, then
//! the body (and, when it failed, `gh`'s own line after it, kept by
//! [`crate::gh::quiet`]). The headers say when GitHub wants us to slow down:
//! `Retry-After`, or `X-RateLimit-Remaining: 0` until `X-RateLimit-Reset`.

/// One answer from GitHub.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Answer {
    /// The HTTP status (0: `gh` didn't get one, as when it can't connect).
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    /// What `gh` said when it failed (`gh: Not Found (HTTP 404)`).
    pub(crate) gh_error: Option<String>,
}

impl Answer {
    pub(crate) fn parse(out: &str) -> Answer {
        let mut answer = Answer::default();
        let mut rest = out;
        // Several responses (a redirect) print one header block each.
        while let Some(start) = rest.find("HTTP/") {
            if !rest[..start].trim().is_empty() {
                break;
            }
            let block = &rest[start..];
            let (head, body) = match (block.find("\r\n\r\n"), block.find("\n\n")) {
                (Some(a), Some(b)) if a < b => (&block[..a], &block[a + 4..]),
                (_, Some(b)) => (&block[..b], &block[b + 2..]),
                (Some(a), None) => (&block[..a], &block[a + 4..]),
                (None, None) => (block, ""),
            };
            let mut lines = head.lines();
            answer.status = lines
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            answer.headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                .collect();
            rest = body;
        }
        let mut body = rest.trim_end().to_owned();
        if let Some(at) =
            body.rfind("\ngh: ").map(|i| i + 1).or_else(|| body.starts_with("gh: ").then_some(0))
        {
            answer.gh_error = Some(body[at + 4..].trim().to_owned());
            body.truncate(at);
        }
        body.trim().clone_into(&mut answer.body);
        answer
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub(crate) fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Until when GitHub asked us to wait (Unix seconds), if it did.
    pub(crate) fn wait_until(&self, now: u64) -> Option<u64> {
        if let Some(secs) = self.header("retry-after").and_then(|v| v.parse::<u64>().ok()) {
            return Some(now + secs.max(1));
        }
        let limited = matches!(self.status, 403 | 429);
        if self.header("x-ratelimit-remaining") == Some("0")
            && (limited || self.status == 0 || self.ok())
        {
            let reset = self.header("x-ratelimit-reset").and_then(|v| v.parse::<u64>().ok());
            // Out of requests: wait for the reset (a 200 with 0 left too).
            return Some(reset.filter(|r| *r > now).unwrap_or(now + 60));
        }
        let lower = self.body.to_ascii_lowercase();
        if limited && (lower.contains("rate limit") || lower.contains("abuse")) {
            // A secondary limit without a header: GitHub says wait a minute.
            return Some(now + 60);
        }
        None
    }

    /// Why it failed, in GitHub's or `gh`'s words.
    pub(crate) fn error(&self) -> String {
        let message = hal_sdk::json::Value::parse(&self.body).and_then(|v| {
            let m = v.get("message")?.as_str()?.to_owned();
            let detail = v
                .get("errors")
                .and_then(|e| e.as_array())
                .and_then(|e| e.first())
                .and_then(|e| e.get("message").or_else(|| e.get("code")))
                .and_then(|e| e.as_str())
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            Some(format!("{m}{detail}"))
        });
        match (message, &self.gh_error) {
            (Some(m), _) if self.status > 0 => format!("GitHub said {}: {m}", self.status),
            (_, Some(e)) => crate::gh::failure(&format!("gh: {e}")),
            _ if self.status > 0 => format!("GitHub said {}.", self.status),
            _ => crate::gh::failure(&self.body),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_headers_and_body() {
        let a = Answer::parse(
            "HTTP/2.0 201 Created\r\nX-Ratelimit-Remaining: 4999\r\nContent-Type: json\r\n\r\n\
             {\"number\": 12}\n",
        );
        assert_eq!(a.status, 201);
        assert!(a.ok());
        assert_eq!(a.header("x-ratelimit-remaining"), Some("4999"));
        assert_eq!(a.body, "{\"number\": 12}");
        assert_eq!(a.wait_until(100), None);
    }

    #[test]
    fn failures_keep_github_and_gh_words() {
        let a = Answer::parse(
            "HTTP/2.0 404 Not Found\nContent-Type: json\n\n{\"message\":\"Not Found\"}\ngh: Not \
             Found (HTTP 404)\n",
        );
        assert_eq!(a.status, 404);
        assert_eq!(a.gh_error.as_deref(), Some("Not Found (HTTP 404)"));
        assert_eq!(a.error(), "GitHub said 404: Not Found");
        let offline = Answer::parse("gh: error connecting to api.github.com\n");
        assert_eq!(offline.status, 0);
        assert!(offline.error().contains("error connecting"));
        let validation = Answer::parse(
            "HTTP/2.0 422 Unprocessable\n\n{\"message\":\"Validation Failed\",\"errors\":[{\"code\":\"invalid\"}]}",
        );
        assert_eq!(validation.error(), "GitHub said 422: Validation Failed (invalid)");
    }

    #[test]
    fn rate_limits_say_how_long_to_wait() {
        let retry = Answer::parse("HTTP/2.0 403 Forbidden\nRetry-After: 30\n\n{}");
        assert_eq!(retry.wait_until(100), Some(130));
        let spent = Answer::parse(
            "HTTP/2.0 403 Forbidden\nX-Ratelimit-Remaining: 0\nX-Ratelimit-Reset: 500\n\n{}",
        );
        assert_eq!(spent.wait_until(100), Some(500));
        let last =
            Answer::parse("HTTP/2.0 200 OK\nX-Ratelimit-Remaining: 0\nX-Ratelimit-Reset: 50\n\n{}");
        assert_eq!(last.wait_until(100), Some(160));
        let secondary = Answer::parse(
            "HTTP/2.0 403 Forbidden\n\n{\"message\":\"You have exceeded a secondary rate limit\"}",
        );
        assert_eq!(secondary.wait_until(100), Some(160));
        let denied =
            Answer::parse("HTTP/2.0 403 Forbidden\n\n{\"message\":\"Resource not accessible\"}");
        assert_eq!(denied.wait_until(100), None);
    }
}
