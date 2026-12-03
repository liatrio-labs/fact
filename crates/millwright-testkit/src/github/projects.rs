//! Projects v2 of [`FakeGitHub`]: the GraphQL calls that read and write the single-select
//! status field of a task.
//!
//! The fake answers the three calls that mw makes: the lookup of the project, its field and the
//! item of a task; adding a task to a project; and setting the option of the field.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use millwright_adapters::http::HttpResponse;

use super::{FakeGitHub, reply};

#[derive(Debug, Clone)]
struct Project {
    field: String,
    options: Vec<String>,
}

#[derive(Debug, Clone)]
struct Item {
    project: (String, u64),
    task: u64,
    status: Option<String>,
}

/// The projects and the items of the fake.
#[derive(Debug, Default)]
pub(super) struct Projects {
    projects: BTreeMap<(String, u64), Project>,
    items: Vec<Item>,
}

fn project_id((owner, number): &(String, u64)) -> String {
    format!("PVT_{owner}_{number}")
}

fn field_id(key: &(String, u64)) -> String {
    format!("PVTSSF_{}", project_id(key))
}

fn option_id(key: &(String, u64), index: usize) -> String {
    format!("OPT_{}_{index}", project_id(key))
}

fn variable<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.pointer(&format!("/variables/{name}"))
        .and_then(Value::as_str)
}

impl Projects {
    pub(super) fn put(&mut self, owner: &str, number: u64, field: &str, options: &[&str]) {
        self.projects.insert(
            (owner.to_owned(), number),
            Project {
                field: field.to_owned(),
                options: options.iter().map(|option| (*option).to_owned()).collect(),
            },
        );
    }

    pub(super) fn status_of(&self, task: u64) -> Option<String> {
        self.items
            .iter()
            .find(|item| item.task == task)
            .and_then(|item| item.status.clone())
    }

    pub(super) fn items_of(&self, task: u64) -> usize {
        self.items.iter().filter(|item| item.task == task).count()
    }

    pub(super) fn graphql(&mut self, body: &Value) -> HttpResponse {
        let query = body.get("query").and_then(Value::as_str).unwrap_or("");
        if query.contains("addProjectV2ItemById") {
            return self.add(body);
        }
        if query.contains("updateProjectV2ItemFieldValue") {
            return self.set(body);
        }
        self.lookup(body)
    }

    fn lookup(&self, body: &Value) -> HttpResponse {
        let owner = variable(body, "owner").unwrap_or("");
        let number = body
            .pointer("/variables/number")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wanted = variable(body, "field").unwrap_or("Status");
        let task = body
            .pointer("/variables/issueNumber")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let key = (owner.to_owned(), number);
        let project = self.projects.get(&key).map(|project| {
            let field = (project.field == wanted).then(|| {
                let options: Vec<Value> = project
                    .options
                    .iter()
                    .enumerate()
                    .map(|(index, name)| json!({ "id": option_id(&key, index), "name": name }))
                    .collect();
                json!({ "id": field_id(&key), "options": options })
            });
            json!({ "id": project_id(&key), "field": field })
        });
        let nodes: Vec<Value> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.task == task)
            .map(|(index, item)| {
                json!({
                    "id": format!("PVTI_{index}"),
                    "project": { "id": project_id(&item.project) },
                    "fieldValueByName": item.status.as_ref().map(|name| json!({ "name": name })),
                })
            })
            .collect();
        reply(
            200,
            &json!({ "data": {
                "organization": project.map(|project| json!({ "projectV2": project })),
                "user": null,
                "repository": { "issueOrPullRequest": {
                    "id": format!("I_{task}"),
                    "projectItems": { "nodes": nodes },
                } },
            } }),
        )
    }

    fn add(&mut self, body: &Value) -> HttpResponse {
        let project = variable(body, "projectId").unwrap_or("");
        let content = variable(body, "contentId").unwrap_or("");
        let key = self
            .projects
            .keys()
            .find(|key| project_id(key) == project)
            .cloned();
        let task = content
            .strip_prefix("I_")
            .and_then(|number| number.parse::<u64>().ok());
        let (Some(project), Some(task)) = (key, task) else {
            return reply(
                200,
                &json!({ "data": null, "errors": [{ "message": "Could not resolve to a node" }] }),
            );
        };
        self.items.push(Item {
            project,
            task,
            status: None,
        });
        reply(
            200,
            &json!({ "data": { "addProjectV2ItemById": {
                "item": { "id": format!("PVTI_{}", self.items.len() - 1) },
            } } }),
        )
    }

    fn set(&mut self, body: &Value) -> HttpResponse {
        let item = variable(body, "itemId")
            .and_then(|id| id.strip_prefix("PVTI_"))
            .and_then(|index| index.parse::<usize>().ok());
        let option = variable(body, "optionId").unwrap_or("");
        let name = item
            .and_then(|index| self.items.get(index))
            .and_then(|item| {
                let project = self.projects.get(&item.project)?;
                project
                    .options
                    .iter()
                    .enumerate()
                    .find(|(index, _)| option_id(&item.project, *index) == option)
                    .map(|(_, name)| name.clone())
            });
        let (Some(index), Some(name)) = (item, name) else {
            return reply(
                200,
                &json!({ "data": null, "errors": [{ "message": "Could not resolve to a node" }] }),
            );
        };
        self.items[index].status = Some(name);
        reply(
            200,
            &json!({ "data": { "updateProjectV2ItemFieldValue": {
                "projectV2Item": { "id": format!("PVTI_{index}") },
            } } }),
        )
    }
}

impl FakeGitHub {
    /// A Projects v2 project `owner` `number` whose single-select field `field` has `options`.
    pub fn put_project(&self, owner: &str, number: u64, field: &str, options: &[&str]) {
        self.lock().projects.put(owner, number, field, options);
    }

    /// The status that the project holds for the task, when it is on a project and has one.
    #[must_use]
    pub fn project_status(&self, task: u64) -> Option<String> {
        self.lock().projects.status_of(task)
    }

    /// How many project items stand for the task.
    #[must_use]
    pub fn project_items(&self, task: u64) -> usize {
        self.lock().projects.items_of(task)
    }
}
