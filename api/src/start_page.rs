//! What a browser shows while a workspace starts, or when it cannot.
//!
//! Only for opening a page. The dashboard's own requests, and anything else that
//! asks for data, keep getting the JSON of [`AppError`].

use axum::http::header::{ACCEPT, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::{request, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::error::AppError;

const PAGE: &str = include_str!("start_page.html");

/// The page is self-contained and talks only to the address it is served from.
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; \
     script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'self'";

/// Whether this request is a person opening a page.
pub fn is_wanted(parts: &request::Parts) -> bool {
    parts.method == Method::GET
        && parts
            .headers
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|accept| accept.contains("text/html"))
}

/// "Your workspace is starting", which opens it as soon as it answers.
pub fn starting(step: &str) -> Response {
    // Not 200: nothing may keep this in place of the workspace's own page.
    page(StatusCode::SERVICE_UNAVAILABLE, "waiting", step)
}

/// The page for `error`, with the status the error has as JSON.
pub fn for_error(error: AppError) -> Response {
    match error {
        AppError::WorkspaceProvisioning(step) => starting(&step),
        AppError::Unauthorized => page(StatusCode::UNAUTHORIZED, "signed-out", ""),
        error => {
            // A database error must not reach the person.
            let detail = match &error {
                AppError::Db(_) => "internal server error".to_string(),
                error => error.to_string(),
            };
            page(error.into_response().status(), "problem", &detail)
        }
    }
}

fn page(status: StatusCode, state: &str, detail: &str) -> Response {
    let base = std::env::var("CITYHALL_BASE_URL").unwrap_or_default();
    (
        status,
        [
            (CONTENT_TYPE, "text/html; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
            (CONTENT_SECURITY_POLICY, POLICY),
        ],
        render(state, detail, &base),
    )
        .into_response()
}

fn render(state: &str, detail: &str, base: &str) -> String {
    let link = if base.starts_with("http://") || base.starts_with("https://") {
        format!(r#"<a href="{}">Go to CityHall</a>"#, escape(base))
    } else {
        String::new()
    };
    // The detail last, so a message cannot bring a placeholder of its own.
    PAGE.replace("{{state}}", state)
        .replace("{{link}}", &link)
        .replace("{{detail}}", &escape(detail))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    fn parts(method: &str, accept: &str) -> request::Parts {
        let req = Request::builder().method(method).header("accept", accept);
        req.body(()).unwrap().into_parts().0
    }

    #[test]
    fn only_opening_a_page_gets_one() {
        assert!(is_wanted(&parts("GET", "text/html,application/xml;q=0.9")));
        assert!(!is_wanted(&parts("GET", "application/json")));
        assert!(!is_wanted(&parts("GET", "*/*")));
        assert!(!is_wanted(&parts("POST", "text/html")));
    }

    #[test]
    fn a_message_is_text_and_never_markup() {
        let html = render("problem", "<script>x</script> {{link}} \"", "");
        assert!(html.contains("&lt;script&gt;x&lt;/script&gt; {{link}} &quot;"));
        assert!(html.contains(r#"data-state="problem""#));
        assert!(!html.contains("{{detail}}") && !html.contains("{{state}}"));
    }

    #[test]
    fn links_back_only_to_a_configured_address() {
        assert!(
            render("waiting", "", "https://ch.example").contains(r#"href="https://ch.example""#)
        );
        assert!(!render("waiting", "", "").contains("<a href"));
        assert!(!render("waiting", "", "javascript:x").contains("<a href"));
    }

    #[test]
    fn each_error_gets_its_state_and_status() {
        let status = |e| for_error(e).status();
        assert_eq!(status(AppError::Unauthorized), StatusCode::UNAUTHORIZED);
        assert_eq!(status(AppError::Forbidden("no")), StatusCode::FORBIDDEN);
        for e in [
            AppError::WorkspaceProvisioning("pulling".into()),
            AppError::WorkspaceUnavailable("down".into()),
        ] {
            assert_eq!(status(e), StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}
