use super::*;
use axum::http::HeaderValue;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/", get(index))
}

/// The `/` bootstrap exchange (H-5 / SERVE-1).
///
/// Browsers follow the console-printed URL `http://127.0.0.1:PORT/?token=…`:
///
/// - a matching `?token=` inside its five-minute TTL gets a 302 to the clean
///   `/` plus an HttpOnly `bookforge_session` cookie. The bootstrap token is
///   never echoed and never stored in the cookie — the cookie carries a fresh
///   session id minted by the exchange.
/// - an expired token gets the expiry-guidance page; a wrong token (or a
///   tripped failed-exchange limiter) gets a bare 401. Neither leaks anything.
/// - a caller that already holds the session cookie may load the full
///   dashboard HTML directly; everyone else gets the login page.
async fn index(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !state.auth.enabled {
        // Old behavior restored by --no-auth: dashboard with no embedded token
        // anywhere, protected by loopback bind + Host allowlist + per-mutation
        // same-origin checks only.
        return Html(DASHBOARD_HTML.clone()).into_response();
    }

    // A caller that already holds a live session is already in: reusing the
    // bootstrap link (or a stale copy of it) must neither re-run the one-time
    // exchange nor feed the failed-exchange limiter, so serve the dashboard.
    if state.auth.has_session(session_cookie_from(&headers)) {
        return Html(DASHBOARD_HTML.clone()).into_response();
    }

    if let Some(candidate) = query.as_deref().and_then(query_param_token) {
        // The exchange mints sessions and advances the failed-attempt limiter,
        // so like every other state change it is same-origin gated: only a
        // browser navigation (sec-fetch-site none/same-origin) or a same-origin
        // fetch may attempt it. A cross-site page must not be able to burn the
        // limiter or race the one-time token.
        if is_cross_site_browser_request(&headers) {
            return forbidden("cross-site dashboard request rejected");
        }
        return match state.auth.exchange_bootstrap(candidate) {
            BootstrapOutcome::Granted(session_id) => {
                let mut response = Response::new(axum::body::Body::empty());
                *response.status_mut() = StatusCode::FOUND;
                response
                    .headers_mut()
                    .insert("location", HeaderValue::from_static("/"));
                response
                    .headers_mut()
                    .insert("set-cookie", build_session_cookie(&session_id));
                response
            }
            BootstrapOutcome::Expired => Html(LOGIN_EXPIRED_HTML).into_response(),
            BootstrapOutcome::Rejected => unauthorized().into_response(),
        };
    }

    // No `?token=`: everyone else gets the pointer to the console-printed link.
    Html(LOGIN_HTML).into_response()
}

/// Extract a lone `token` parameter from a raw query string. Values are hex,
/// so percent-decoding is never needed; anything longer than a valid token
/// cannot match anyway and is simply compared and rejected.
fn query_param_token(query: &str) -> Option<&str> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .filter(|token| !token.is_empty())
}

const LOGIN_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>BookForge — Sign in</title>
<style>
:root{--bg:#f6f3ec;--card:#ffffff;--soft:#f4efe4;--line:#e4dccb;--ink:#1f1a16;--muted:#665d53;--accent:#b86f18;--accentsoft:#fbf3e4;--accentline:#e6cca0;--serif:'Iowan Old Style','Palatino Linotype',Palatino,Georgia,serif;--sans:system-ui,-apple-system,'Segoe UI',Roboto,sans-serif;--mono:ui-monospace,SFMono-Regular,Consolas,Menlo,monospace}
@media (prefers-color-scheme:dark){:root{--bg:#15120f;--card:#241f19;--soft:#1b1713;--line:#342d24;--ink:#f0e9de;--muted:#b6aa9a;--accent:#e08a52;--accentsoft:#2e2219;--accentline:#573d2a}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--ink);font:14px/1.6 var(--sans)}
.auth-card{width:100%;max-width:460px;background:var(--card);border:1px solid var(--line);border-radius:16px;padding:34px 32px;box-shadow:0 12px 32px -16px rgba(24,18,12,.18)}
.auth-kicker{font:600 11px var(--sans);text-transform:uppercase;letter-spacing:.08em;color:var(--accent);margin-bottom:8px}
.auth-brand{font:600 30px/1.1 var(--serif);letter-spacing:-.015em;margin:0 0 8px;color:var(--ink)}
.auth-lead{margin:0 0 22px;color:var(--muted);font-size:14.5px}
.auth-box{background:var(--soft);border:1px solid var(--line);border-radius:12px;padding:16px 18px;margin-bottom:18px}
.auth-box p{margin:0 0 10px;color:var(--ink);font-size:13.5px}
.auth-box p:last-child{margin-bottom:0;color:var(--muted)}
code{font:500 12px/1.5 var(--mono);background:var(--accentsoft);border:1px solid var(--accentline);color:var(--ink);padding:2px 6px;border-radius:6px;word-break:break-all}
.auth-foot{margin:0;font-size:12.5px;color:var(--muted)}
</style>
</head>
<body>
<main class="auth-card">
  <div class="auth-kicker">Local literary studio</div>
  <h1 class="auth-brand">BookForge dashboard</h1>
  <p class="auth-lead">This dashboard is private and bound to your local machine.</p>
  <div class="auth-box">
    <p>Open the one-time sign-in link that <code>bookforge serve</code> printed in its terminal:</p>
    <p><code>http://127.0.0.1:&lt;port&gt;/?token=…</code></p>
  </div>
  <p class="auth-foot">If you started the server elsewhere, run <code>bookforge serve</code> again in a terminal you can see.</p>
</main>
</body>
</html>"#;

/// Shown when a sign-in link has outlived its five-minute bootstrap window.
/// Helpful, but never exposes the token or a session id.
const LOGIN_EXPIRED_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>BookForge — Sign-in link expired</title>
<style>
:root{--bg:#f6f3ec;--card:#ffffff;--soft:#fdf3df;--line:#e4dccb;--warn:#9f6110;--warnline:#ebd09c;--ink:#1f1a16;--muted:#665d53;--accent:#b86f18;--serif:'Iowan Old Style','Palatino Linotype',Palatino,Georgia,serif;--sans:system-ui,-apple-system,'Segoe UI',Roboto,sans-serif;--mono:ui-monospace,SFMono-Regular,Consolas,Menlo,monospace}
@media (prefers-color-scheme:dark){:root{--bg:#15120f;--card:#241f19;--soft:#2e2517;--line:#342d24;--warn:#e5ad55;--warnline:#544225;--ink:#f0e9de;--muted:#b6aa9a;--accent:#e08a52}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--ink);font:14px/1.6 var(--sans)}
.auth-card{width:100%;max-width:460px;background:var(--card);border:1px solid var(--line);border-radius:16px;padding:34px 32px;box-shadow:0 12px 32px -16px rgba(24,18,12,.18)}
.auth-kicker{font:600 11px var(--sans);text-transform:uppercase;letter-spacing:.08em;color:var(--warn);margin-bottom:8px}
.auth-brand{font:600 30px/1.1 var(--serif);letter-spacing:-.015em;margin:0 0 8px;color:var(--ink)}
.auth-box{background:var(--soft);border:1px solid var(--warnline);border-radius:12px;padding:16px 18px;margin:18px 0;color:var(--ink);font-size:13.5px}
code{font:500 12px/1.5 var(--mono);background:var(--card);border:1px solid var(--line);color:var(--ink);padding:2px 6px;border-radius:6px}
.auth-foot{margin:0;font-size:13px;color:var(--muted)}
</style>
</head>
<body>
<main class="auth-card">
  <div class="auth-kicker">Session link expired</div>
  <h1 class="auth-brand">BookForge dashboard</h1>
  <div class="auth-box">That sign-in link has expired — the link <code>bookforge serve</code> prints is only valid for the first five minutes the server is running.</div>
  <p class="auth-foot">Run <code>bookforge serve</code> again in a terminal you can see and open the fresh link it prints.</p>
</main>
</body>
</html>"#;

pub(super) const DASHBOARD_HTML_TEMPLATE: &str = include_str!("dashboard.html");
pub(super) const DASHBOARD_CSS: &str = include_str!("dashboard.css");
pub(super) const DASHBOARD_JS: &str = include_str!("dashboard.js");

pub(super) fn assemble_dashboard_html(template: &str, css: &str, js: &str) -> String {
    let template = template.replace("\r\n", "\n");
    let css = css.replace("\r\n", "\n");
    let js = js.replace("\r\n", "\n");
    let version = crate::dashboard_version_label();

    template
        .replace("{{BOOKFORGE_DASHBOARD_VERSION}}", &version)
        .replace("{{BOOKFORGE_DASHBOARD_CSS}}", &css)
        .replace("{{BOOKFORGE_DASHBOARD_JS}}", &js)
}

pub(super) static DASHBOARD_HTML: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    assemble_dashboard_html(DASHBOARD_HTML_TEMPLATE, DASHBOARD_CSS, DASHBOARD_JS)
});

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard must be served byte-stable with no token/session
    /// placeholder left for the server to substitute — nothing secret is ever
    /// embedded in HTML or JS.
    #[test]
    fn dashboard_assets_carry_no_token_or_session_placeholders() {
        for forbidden_marker in [
            "sessionStorage",
            "x-bookforge-csrf",
            "__BOOKFORGE_",
            "bookforge_session=",
        ] {
            assert!(
                !DASHBOARD_HTML.contains(forbidden_marker),
                "dashboard contains a client-readable credential marker"
            );
        }
    }

    #[test]
    fn login_pages_never_carry_a_token_or_session_placeholder() {
        for page in [LOGIN_HTML, LOGIN_EXPIRED_HTML] {
            assert!(!page.contains("__BOOKFORGE_"));
            assert!(!page.contains("bookforge_session="));
            // The link text intentionally shows the URL shape (`?token=…`),
            // but no concrete value and no substitute-able placeholder.
            assert!(!page.contains("feedface"));
        }
    }

    #[test]
    fn query_param_token_accepts_only_the_token_key() {
        assert_eq!(query_param_token("token=abcd"), Some("abcd"));
        assert_eq!(query_param_token("provider=mock&token=ef12"), Some("ef12"));
        assert_eq!(query_param_token("tokens=ef12"), None);
        assert_eq!(query_param_token(""), None);
    }
}
