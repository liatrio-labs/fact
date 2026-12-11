//! `status.set`: the status of a task as a single-select field of a Projects v2 project
//! (`docs/specs/0004-providers.md`, "GitHub Issues project tool adapter").

use serde_json::{Value, json};

use super::GitHubIssues;
use crate::http::Method;
use crate::model::{ProviderError, TaskId};

/// The default name of the single-select field that holds the status.
pub const DEFAULT_STATUS_FIELD: &str = "Status";

/// The project and the field that `status.set` writes: `project-tool.project`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTarget {
    /// The organization or user that owns the project.
    pub owner: String,
    /// The number of the project.
    pub number: u64,
    /// The name of the single-select field.
    pub status_field: String,
}

impl ProjectTarget {
    /// The project `number` of `owner`, with the field `Status`.
    #[must_use]
    pub fn new(owner: &str, number: u64) -> Self {
        Self {
            owner: owner.to_owned(),
            number,
            status_field: DEFAULT_STATUS_FIELD.to_owned(),
        }
    }

    /// Use another field than `Status`.
    #[must_use]
    pub fn with_field(mut self, field: &str) -> Self {
        field.clone_into(&mut self.status_field);
        self
    }
}

const ITEM: &str = "id projectItems(first:20){nodes{id project{id} \
     fieldValueByName(name:$field){... on ProjectV2ItemFieldSingleSelectValue{name}}}}";

fn lookup_query() -> String {
    format!(
        "query($owner:String!,$number:Int!,$field:String!,$repoOwner:String!,$repoName:String!,\
         $issueNumber:Int!){{\
         organization(login:$owner){{projectV2(number:$number){{id field(name:$field){{\
         ... on ProjectV2SingleSelectField{{id options{{id name}}}}}}}}}} \
         user(login:$owner){{projectV2(number:$number){{id field(name:$field){{\
         ... on ProjectV2SingleSelectField{{id options{{id name}}}}}}}}}} \
         repository(owner:$repoOwner,name:$repoName){{issueOrPullRequest(number:$issueNumber){{\
         ... on Issue{{{ITEM}}} ... on PullRequest{{{ITEM}}}}}}}}}"
    )
}

const ADD_ITEM: &str = "mutation($projectId:ID!,$contentId:ID!){addProjectV2ItemById(\
     input:{projectId:$projectId,contentId:$contentId}){item{id}}}";

const SET_VALUE: &str = "mutation($projectId:ID!,$itemId:ID!,$fieldId:ID!,$optionId:String!){\
     updateProjectV2ItemFieldValue(input:{projectId:$projectId,itemId:$itemId,fieldId:$fieldId,\
     value:{singleSelectOptionId:$optionId}}){projectV2Item{id}}}";

/// What one lookup of the project and the task found.
struct Found {
    project_id: String,
    field_id: Option<String>,
    options: Vec<(String, String)>,
    content_id: Option<String>,
    item: Option<String>,
    status: Option<String>,
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

impl GitHubIssues {
    async fn graphql(&self, query: &str, variables: Value) -> Result<Value, ProviderError> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let response = self
            .client
            .request(Method::Post, "/graphql", Some(body))
            .await
            .map_err(|error| super::failure(&error, "/graphql"))?;
        let answer: Value =
            serde_json::from_str(&response.body).map_err(|error| ProviderError::Failed {
                reason: format!("GitHub sent a body that is not JSON on /graphql: {error}"),
            })?;
        if let Some(first) = answer
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.first())
            .filter(|_| answer.get("data").is_none_or(Value::is_null))
        {
            return Err(ProviderError::Failed {
                reason: format!(
                    "GitHub refused the Projects request: {}",
                    first
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("no reason given")
                ),
            });
        }
        Ok(answer)
    }

    fn project_target(&self) -> Result<&ProjectTarget, ProviderError> {
        self.project.as_ref().ok_or_else(|| ProviderError::Refused {
            reason: "`set-status` needs `project-tool.project` in `_factory.md`".to_owned(),
        })
    }

    async fn find_in_project(&self, id: &TaskId) -> Result<Found, ProviderError> {
        let target = self.project_target()?;
        let answer = self
            .graphql(
                &lookup_query(),
                json!({
                    "owner": target.owner,
                    "number": target.number,
                    "field": target.status_field,
                    "repoOwner": self.owner,
                    "repoName": self.repo,
                    "issueNumber": super::number(id)?,
                }),
            )
            .await?;
        let project = answer
            .pointer("/data/organization/projectV2")
            .filter(|node| !node.is_null())
            .or_else(|| {
                answer
                    .pointer("/data/user/projectV2")
                    .filter(|node| !node.is_null())
            })
            .ok_or_else(|| ProviderError::NotFound {
                what: format!("project {}/#{}", target.owner, target.number),
            })?;
        let project_id = text(project, "/id").ok_or_else(|| ProviderError::Failed {
            reason: "the project has no id".to_owned(),
        })?;
        let options = project
            .pointer("/field/options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|option| Some((text(option, "/id")?, text(option, "/name")?)))
            .collect();
        let issue = answer.pointer("/data/repository/issueOrPullRequest");
        let item = issue
            .and_then(|node| node.pointer("/projectItems/nodes"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|node| text(node, "/project/id").as_deref() == Some(project_id.as_str()));
        Ok(Found {
            field_id: text(project, "/field/id"),
            options,
            content_id: issue.and_then(|node| text(node, "/id")),
            status: item.and_then(|node| text(node, "/fieldValueByName/name")),
            item: item.and_then(|node| text(node, "/id")),
            project_id,
        })
    }

    /// Sets the status of the task: the option of the status field named `name`, in any case.
    /// A task that is not on the project is added to it first. A repeat changes nothing.
    pub(super) async fn set_project_status(
        &self,
        id: &TaskId,
        name: &str,
    ) -> Result<(), ProviderError> {
        let target = self.project_target()?;
        let found = self.find_in_project(id).await?;
        let field_id = found.field_id.ok_or_else(|| ProviderError::NotFound {
            what: format!(
                "the single-select field `{}` of the project",
                target.status_field
            ),
        })?;
        let option_id = found
            .options
            .iter()
            .find(|(_, option)| option.eq_ignore_ascii_case(name))
            .map(|(option_id, _)| option_id.clone())
            .ok_or_else(|| ProviderError::NotFound {
                what: format!("the option `{name}` of the field `{}`", target.status_field),
            })?;
        if found
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case(name))
        {
            return Ok(());
        }
        let item_id = if let Some(item) = found.item {
            item
        } else {
            let content = found.content_id.ok_or_else(|| ProviderError::NotFound {
                what: format!("task #{} on GitHub", id.as_str()),
            })?;
            let added = self
                .graphql(
                    ADD_ITEM,
                    json!({ "projectId": found.project_id, "contentId": content }),
                )
                .await?;
            text(&added, "/data/addProjectV2ItemById/item/id").ok_or_else(|| {
                ProviderError::Failed {
                    reason: format!("could not add #{} to the project", id.as_str()),
                }
            })?
        };
        self.graphql(
            SET_VALUE,
            json!({
                "projectId": found.project_id,
                "itemId": item_id,
                "fieldId": field_id,
                "optionId": option_id,
            }),
        )
        .await?;
        Ok(())
    }

    /// The status of the task on the project, when the adapter has a project and the task is on
    /// it. A project that cannot be read gives `None`, so reading a task never fails for it.
    pub(super) async fn project_status(&self, id: &TaskId) -> Option<String> {
        self.project.as_ref()?;
        self.find_in_project(id).await.ok()?.status
    }
}
