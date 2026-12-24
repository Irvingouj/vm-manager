//! Step 3. Finish the exchange at the registered callback, then deliver
//! its outcome once, at an address that contains no provider parameters.

use std::collections::VecDeque;
use std::time::Duration;

use hyper::StatusCode;
use hyper::header::{HeaderValue, REFERRER_POLICY};
use hyper::http::request::Parts;
use parking_lot::Mutex;

use super::connection::Pinned;
use super::path::OidcPattern;
use super::sessions::log_database;
use super::under_way::{NotTaken, Opened, ToolUnderWay, UnderWay};
use super::{Answer, CallbackParams, ExchangeProblem, Given, Oidc, given, pages};
use crate::cookies;
use crate::credentials::secret::{Secret, digest, same};
use crate::hidden::HiddenText;
use crate::registry::ApplicationName;
use crate::throttle::Throttle;

const TTL: Duration = Duration::from_secs(60);

enum Destination {
    Application {
        session: i64,
        application: ApplicationName,
        next: String,
        state: HiddenText,
        port: Option<u16>,
    },
    Tool(Secret),
    Failed {
        problem: ExchangeProblem,
        again: String,
    },
    ToolFailed(ExchangeProblem),
    TooOld,
    Unavailable {
        again: Option<String>,
    },
}

struct View {
    selector: String,
    browser: [u8; 32],
    issued: Throttle,
    destination: Destination,
}

/// Only completed callbacks occupy places. Chosen by the agent: allow
/// 1024 simultaneous redirects for up to a minute. Drop the oldest when
/// full. Expiry, eviction and restart all lead to the same refusal.
#[derive(Default)]
pub(super) struct Results(Mutex<VecDeque<View>>);

impl Results {
    fn keep(&self, selector: String, browser: [u8; 32], destination: Destination) {
        let mut views = self.0.lock();
        while views.front().is_some_and(|v| v.issued.is_due(TTL)) || views.len() >= 1024 {
            views.pop_front();
        }
        let issued = Throttle::default();
        issued.mark();
        views.push_back(View {
            selector,
            browser,
            issued,
            destination,
        });
    }

    fn take(&self, selector: &str, browser: &[u8; 32]) -> Option<Destination> {
        let mut views = self.0.lock();
        let index = views
            .iter()
            .position(|v| v.selector == selector && same(&v.browser, browser))?;
        let view = views.remove(index)?;
        (!view.issued.is_due(TTL)).then_some(view.destination)
    }
}

fn redirect(path: &str, cookies: Vec<HeaderValue>) -> Answer {
    let mut answer = pages::redirect(path, cookies);
    answer
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    answer
}

pub(super) fn failed_redirect() -> Answer {
    redirect(OidcPattern::Result.word(), Vec::new())
}

impl Oidc {
    fn result_browser(&self, parts: &Parts) -> Option<[u8; 32]> {
        cookies::find(&parts.headers, cookies::sign_in_name(self.scheme())).map(digest)
    }

    pub(super) async fn callback_step(
        &self,
        parts: &Parts,
        port: Option<u16>,
        query: CallbackParams,
    ) -> Answer {
        let (Given::Short(state), Some(browser)) =
            (given(&query.state), self.result_browser(parts))
        else {
            return failed_redirect();
        };
        let Ok(selector) = crate::random::hex::<16>() else {
            return failed_redirect();
        };
        let mut cookies = Vec::new();
        let opened = self.states.open(state, Some(&browser));
        let destination = match (opened, self.live.pin()) {
            (Err(NotTaken::Unreadable), _) => return failed_redirect(),
            (Err(NotTaken::TooOld), _) => Destination::TooOld,
            (Err(NotTaken::NoClock), _) | (_, None) => Destination::Unavailable { again: None },
            (Ok(Opened::Tool(tool)), Some(pin)) => {
                self.tool_callback(&pin, &query, &tool, &browser, port)
                    .await
            }
            (Ok(Opened::Application(pending)), Some(pin)) => {
                self.application_callback(&pin, &query, pending, port, &mut cookies)
                    .await
            }
        };
        let path = format!("{}?view={selector}", OidcPattern::Result.word());
        self.results.keep(selector, browser, destination);
        redirect(&path, cookies)
    }

    async fn tool_callback(
        &self,
        pin: &Pinned,
        query: &CallbackParams,
        tool: &ToolUnderWay,
        browser: &[u8; 32],
        port: Option<u16>,
    ) -> Destination {
        let tokens = match self
            .exchanged(
                pin.connection(),
                query,
                &tool.verifier(),
                &tool.nonce(),
                port,
            )
            .await
        {
            Ok(tokens) => tokens,
            Err(problem) => return Destination::ToolFailed(problem),
        };
        match self.tool_awaiting(pin, tool, browser, &tokens).await {
            Some(value) => Destination::Tool(value),
            None => Destination::Unavailable { again: None },
        }
    }

    async fn application_callback(
        &self,
        pin: &Pinned,
        query: &CallbackParams,
        pending: UnderWay,
        port: Option<u16>,
        cookies: &mut Vec<HeaderValue>,
    ) -> Destination {
        let again = || {
            format!(
                "{}{}",
                self.app_origin(&pending.application, port),
                pending.next
            )
        };
        let tokens = match self
            .exchanged(
                pin.connection(),
                query,
                &pending.verifier(),
                &pending.nonce(),
                port,
            )
            .await
        {
            Ok(tokens) => tokens,
            Err(problem) => {
                return Destination::Failed {
                    problem,
                    again: again(),
                };
            }
        };
        let Some(value) = Secret::random() else {
            return Destination::Unavailable {
                again: Some(again()),
            };
        };
        let session = match self
            .sessions
            .begin(
                pin,
                &value.digest(),
                &tokens.claims,
                &tokens.told,
                tokens.refresh_token.as_ref(),
            )
            .await
        {
            Ok(session) => session,
            Err(error) => {
                log_database(&error);
                return Destination::Unavailable {
                    again: Some(again()),
                };
            }
        };
        cookies.extend(self.session_cookie(&value));
        Destination::Application {
            session,
            application: pending.application,
            next: pending.next,
            state: HiddenText::new(pending.state),
            port,
        }
    }

    pub(super) async fn show_result(&self, parts: &Parts, selector: &str) -> Answer {
        let failed = |reason| pages::failed(&self.domain, StatusCode::BAD_REQUEST, reason, None);
        let Some(browser) = self.result_browser(parts) else {
            return failed("This browser did not start this sign-in.");
        };
        match self.results.take(selector, &browser) {
            None => failed("This browser did not start this sign-in."),
            Some(Destination::TooOld) => failed("The sign-in took more than 10 minutes."),
            Some(Destination::Unavailable { again }) => {
                pages::unavailable(&self.domain, again.as_deref())
            }
            Some(Destination::Failed { problem, again }) => pages::failed(
                &self.domain,
                problem.status(),
                &problem.to_string(),
                Some(&again),
            ),
            Some(Destination::ToolFailed(problem)) => {
                pages::tool_failed(&self.domain, problem.status(), &problem.to_string())
            }
            Some(Destination::Tool(value)) => self.tool_confirmation(value, &browser).await,
            Some(Destination::Application {
                session,
                application,
                next,
                state,
                port,
            }) => {
                // Check before even disclosing whether the Application exists.
                match self.sessions.active(session).await {
                    Ok(true) => {}
                    Ok(false) => return failed("This browser did not start this sign-in."),
                    Err(error) => {
                        log_database(&error);
                        return pages::unavailable(&self.domain, None);
                    }
                }
                self.to_application(session, &application, &next, state.as_str(), port)
                    .await
            }
        }
    }
}
