//! The store from the other side of HTTP. This is all the app holds.

use crate::server::encode;
use crate::{Api, ChatInfo, Document, FileInfo, Memory, NewProject, Project, ProjectChange, TraceEvent, clean_path};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::io::Read;

#[derive(Clone)]
pub struct Client {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl Client {
    /// A client of the server at `url`, which is as [`crate::Server::url`] gives it.
    pub fn new(url: &str, token: Option<String>) -> Client {
        let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(60)).build();
        Client { base: url.trim_end_matches('/').to_string(), token, agent }
    }

    /// Where the server is.
    pub fn url(&self) -> &str {
        &self.base
    }

    /// True if a server answers there and takes this client's token.
    pub fn healthy(&self) -> bool {
        self.send("GET", "/v1/health", Body::None).is_ok()
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        let request = self.agent.request(method, &format!("{}{path}", self.base));
        match &self.token {
            Some(token) => request.set("Authorization", &format!("Bearer {token}")),
            None => request,
        }
    }

    fn send(&self, method: &str, path: &str, body: Body) -> Result<ureq::Response> {
        let request = self.request(method, path);
        let sent = match body {
            Body::None => request.call(),
            Body::Json(value) => request.send_json(value),
            Body::Bytes(bytes, media_type) => request.set("Content-Type", media_type).send_bytes(bytes),
        };
        match sent {
            Ok(response) => Ok(response),
            // The server says what was wrong; pass it on as it said it.
            Err(ureq::Error::Status(status, response)) => {
                let said = response.into_json::<Value>().ok().and_then(|v| v["error"].as_str().map(String::from));
                Err(anyhow!(said.unwrap_or_else(|| format!("the store answered {status}"))))
            }
            Err(e) => Err(anyhow!("the store at {} could not be reached: {e}", self.base)),
        }
    }

    fn json(&self, method: &str, path: &str, body: Body) -> Result<Value> {
        self.send(method, path, body)?.into_json().context("the store's answer was not JSON")
    }

    fn file(id: &str, path: &str) -> Result<String> {
        let path = clean_path(path)?;
        Ok(format!("/v1/projects/{}/files/{}", encode(id), path.split('/').map(encode).collect::<Vec<_>>().join("/")))
    }

    fn scope(project: Option<&str>) -> String {
        project.map(|id| format!("project={}", encode(id))).unwrap_or_default()
    }
}

enum Body<'a> {
    None,
    Json(Value),
    Bytes(&'a [u8], &'a str),
}

impl Api for Client {
    fn projects(&self) -> Result<Vec<Project>> {
        Ok(serde_json::from_value(self.json("GET", "/v1/projects", Body::None)?["projects"].take())?)
    }

    fn create_project(&self, new: &NewProject) -> Result<Project> {
        Ok(serde_json::from_value(self.json("POST", "/v1/projects", Body::Json(json!(new)))?)?)
    }

    fn update_project(&self, id: &str, change: &ProjectChange) -> Result<Project> {
        Ok(serde_json::from_value(self.json("PATCH", &format!("/v1/projects/{}", encode(id)), Body::Json(json!(change)))?)?)
    }

    fn delete_project(&self, id: &str) -> Result<()> {
        self.send("DELETE", &format!("/v1/projects/{}", encode(id)), Body::None).map(drop)
    }

    fn board(&self, id: &str) -> Result<Document> {
        Ok(serde_json::from_value(self.json("GET", &format!("/v1/projects/{}/board", encode(id)), Body::None)?)?)
    }

    fn put_board(&self, id: &str, data: &Value) -> Result<u64> {
        self.json("PUT", &format!("/v1/projects/{}/board", encode(id)), Body::Json(data.clone()))?["revision"].as_u64().context("the store did not say which revision it kept")
    }

    fn chats(&self, project: Option<&str>) -> Result<Vec<ChatInfo>> {
        Ok(serde_json::from_value(self.json("GET", &format!("/v1/chats?{}", Client::scope(project)), Body::None)?["chats"].take())?)
    }

    fn create_chat(&self, project: &str, title: &str) -> Result<ChatInfo> {
        Ok(serde_json::from_value(self.json("POST", &format!("/v1/projects/{}/chats", encode(project)), Body::Json(json!({"title": title})))?)?)
    }

    fn rename_chat(&self, chat: &str, title: &str) -> Result<ChatInfo> {
        Ok(serde_json::from_value(self.json("PATCH", &format!("/v1/chats/{}", encode(chat)), Body::Json(json!({"title": title})))?)?)
    }

    fn delete_chat(&self, chat: &str) -> Result<()> {
        self.send("DELETE", &format!("/v1/chats/{}", encode(chat)), Body::None).map(drop)
    }

    fn chat(&self, chat: &str) -> Result<Value> {
        Ok(self.json("GET", &format!("/v1/chats/{}/turns", encode(chat)), Body::None)?["turns"].take())
    }

    fn put_chat(&self, chat: &str, turns: &Value) -> Result<()> {
        self.send("PUT", &format!("/v1/chats/{}/turns", encode(chat)), Body::Json(json!({"turns": turns}))).map(drop)
    }

    fn append_trace(&self, id: &str, events: &[TraceEvent]) -> Result<()> {
        self.send("POST", &format!("/v1/projects/{}/trace", encode(id)), Body::Json(json!({"events": events}))).map(drop)
    }

    fn trace(&self, id: &str, after: i64, limit: u32) -> Result<Vec<TraceEvent>> {
        Ok(serde_json::from_value(self.json("GET", &format!("/v1/projects/{}/trace?after={after}&limit={limit}", encode(id)), Body::None)?["events"].take())?)
    }

    fn memories(&self, project: Option<&str>) -> Result<Vec<Memory>> {
        Ok(serde_json::from_value(self.json("GET", &format!("/v1/memory?{}", Client::scope(project)), Body::None)?["memories"].take())?)
    }

    fn remember(&self, project: Option<&str>, name: &str, content: &str) -> Result<Memory> {
        Ok(serde_json::from_value(self.json("PUT", "/v1/memory", Body::Json(json!({"project": project, "name": name, "content": content})))?)?)
    }

    fn forget(&self, project: Option<&str>, name: &str) -> Result<bool> {
        Ok(self.json("DELETE", &format!("/v1/memory?name={}&{}", encode(name), Client::scope(project)), Body::None)?["deleted"].as_bool().unwrap_or(false))
    }

    fn files(&self, id: &str) -> Result<Vec<FileInfo>> {
        Ok(serde_json::from_value(self.json("GET", &format!("/v1/projects/{}/files", encode(id)), Body::None)?["files"].take())?)
    }

    fn read_file(&self, id: &str, path: &str) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.send("GET", &Client::file(id, path)?, Body::None)?.into_reader().take(crate::MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn write_file(&self, id: &str, path: &str, bytes: &[u8], media_type: &str) -> Result<FileInfo> {
        let media_type = Some(media_type).filter(|m| !m.trim().is_empty()).unwrap_or_else(|| crate::media_type_of(path));
        Ok(serde_json::from_value(self.json("PUT", &Client::file(id, path)?, Body::Bytes(bytes, media_type))?)?)
    }

    fn delete_file(&self, id: &str, path: &str) -> Result<bool> {
        Ok(self.json("DELETE", &Client::file(id, path)?, Body::None)?["deleted"].as_bool().unwrap_or(false))
    }

    fn commit(&self, id: &str, message: &str, files: &std::collections::BTreeMap<String, String>) -> Result<crate::Revision> {
        let v = self.json("POST", &format!("/v1/projects/{}/revisions", encode(id)), Body::Json(serde_json::json!({"message": message, "files": files})))?;
        Ok(serde_json::from_value(v)?)
    }

    fn revisions(&self, id: &str) -> Result<Vec<crate::Revision>> {
        let v = self.json("GET", &format!("/v1/projects/{}/revisions", encode(id)), Body::None)?;
        Ok(serde_json::from_value(v["revisions"].clone())?)
    }

    fn revision_files(&self, id: &str, number: u64) -> Result<std::collections::BTreeMap<String, String>> {
        let v = self.json("GET", &format!("/v1/projects/{}/revisions/{number}", encode(id)), Body::None)?;
        Ok(serde_json::from_value(v["files"].clone())?)
    }
}
