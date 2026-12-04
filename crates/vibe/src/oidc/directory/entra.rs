//! Microsoft Entra ID, asked through Microsoft Graph with the person's own
//! access token (blackbox/CONTRACT.md, "Asking the directory for a
//! person's Groups: How each directory is asked"): `GET
//! <Graph>/v1.0/me/transitiveMemberOf?$select=id,displayName&$top=999`,
//! following `@odata.nextLink` under the same root; of what is answered,
//! the members whose `@odata.type` is `#microsoft.graph.group`, by object
//! id. Nothing here was run against a real tenant.

use serde::Deserialize;
use tokio::time::Instant;
use url::Url;

use super::{
    Asked, Gathered, Kind, MAX_PAGES, NotAnswered, Reason, Refusal, Status, code_of, failed,
    status_of, under,
};
use crate::credentials::secret::Secret;
use crate::oidc::http::Client;
use crate::open::{Member, read};

/// What Graph calls a Group among the objects it answers.
const GROUP_TYPE: &str = "#microsoft.graph.group";

/// The query of the first page, as Microsoft's page writes it.
const FIRST_QUERY: &str = "$select=id,displayName&$top=999";

/// One page of `transitiveMemberOf`.
#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    value: Member<Vec<Member<Object>>>,
    #[serde(default, rename = "@odata.nextLink")]
    next: Member<String>,
}

/// One directory object of a page.
#[derive(Deserialize)]
struct Object {
    #[serde(default, rename = "@odata.type")]
    kind: Member<String>,
    #[serde(default)]
    id: Member<String>,
    #[serde(default, rename = "displayName")]
    display_name: Member<Option<String>>,
}

/// Graph's error body: `error.code`.
#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Member<ErrorMember>,
}

#[derive(Deserialize)]
struct ErrorMember {
    #[serde(default)]
    code: Member<String>,
}

/// The address of the first page under `root`.
fn first_page(root: &Url) -> Option<Url> {
    let mut url = root.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["v1.0", "me", "transitiveMemberOf"]);
    url.set_query(Some(FIRST_QUERY));
    Some(url)
}

/// The person whose access token is `token` asked, by `deadline`.
pub(super) async fn ask(http: &Client, root: &Url, token: &Secret, deadline: Instant) -> Asked {
    let (Some(mut url), Some(authorization)) = (first_page(root), token.bearer()) else {
        return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
    };
    let mut gathered = Gathered::default();
    for _ in 0..MAX_PAGES {
        let answer = match http
            .get_authorized(&url, authorization.clone(), deadline)
            .await
        {
            Ok(answer) => answer,
            Err(failure) => return Asked::NotAnswered(failed(failure)),
        };
        match status_of(&answer) {
            Status::Ok => {}
            Status::Refused => {
                let code = read::<ErrorBody>(&answer.body)
                    .ok()
                    .and_then(|body| body.error.into_is())
                    .and_then(|error| error.code.into_is());
                return Asked::Refused(Refusal {
                    kind: Kind::Entra,
                    status: answer.status,
                    code: code_of(code),
                });
            }
            Status::NotAnswered(why) => return Asked::NotAnswered(why),
        }
        let Ok(page) = read::<Page>(&answer.body) else {
            return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        let Some(objects) = page.value.into_is() else {
            return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        for object in objects.into_iter().filter_map(Member::into_is) {
            if object.kind.is().map(String::as_str) != Some(GROUP_TYPE) {
                continue;
            }
            let Some(id) = object.id.into_is() else {
                continue;
            };
            let name = object.display_name.into_is().flatten();
            if let Err(why) = gathered.add(id, name, None) {
                return Asked::Invalid(why);
            }
        }
        let next = match page.next {
            Member::Absent => return Asked::Answered(gathered.groups),
            Member::Is(next) => Url::parse(&next).ok(),
            Member::Other(_) => None,
        };
        let Some(next) = next else {
            return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        if !under(root, &next) {
            return Asked::NotAnswered(NotAnswered::because(Reason::AnotherRoot));
        }
        url = next;
    }
    Asked::NotAnswered(NotAnswered::because(Reason::TooLarge))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_page_is_asked_as_microsofts_page_writes_it() {
        let root = Url::parse("https://graph.microsoft.com").unwrap();
        assert_eq!(
            first_page(&root).unwrap().as_str(),
            "https://graph.microsoft.com/v1.0/me/transitiveMemberOf?$select=id,displayName&$top=999"
        );
        let national = Url::parse("https://graph.example.test/").unwrap();
        assert_eq!(
            first_page(&national).unwrap().as_str(),
            "https://graph.example.test/v1.0/me/transitiveMemberOf?$select=id,displayName&$top=999"
        );
    }
}
