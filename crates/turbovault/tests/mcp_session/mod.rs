//! Test support for driving the server two ways.
//!
//! [`Direct`] calls it as a handler, the way a dispatcher would after
//! decoding a request: no client, no wire, no schema validation. Most tests
//! want this.
//!
//! [`RecordingSession`] is a client connected in memory, through the real
//! dispatcher: it records the notifications the server sends and answers
//! the requests the server makes (elicitation) with a reply the test chose.
//! Tests of what a client sees (visibility, subscriptions, confirmation)
//! want this.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use turbomcp::client::{
    Client, ClientBuilder, ClientResult, ConnectMode, ElicitationHandler, HandlerContext,
    NotificationHandler,
};
use turbomcp::neutral::{
    self, CallToolResult, CompleteParams, CompleteResult, GetPromptResult, ListParams, Prompt,
    ReadResourceResult, Resource, ResourceTemplate, Tool,
};
use turbomcp::{
    CallToolContext, CompleteContext, GetPromptContext, IntoServerBuilder, ListPromptsContext,
    ListResourceTemplatesContext, ListResourcesContext, ListToolsContext, McpResult,
    ProtocolVersion, ReadResourceContext, RequestContext, ServerBuilder, WithCompletions,
    WithPrompts, WithResources, WithTools,
};
use turbovault::ObsidianMcpServer;

/// The context a direct call runs in: a request of its own, with an id as
/// every dispatched request has, from a client on 2025-11-25 that can't be
/// asked anything.
pub fn context() -> RequestContext {
    static NEXT_ID: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
    let mut ctx = RequestContext::new(ProtocolVersion::V2025_11_25);
    ctx.request_id = Some(turbomcp::RequestId::from(
        NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    ctx
}

/// `arguments` as a JSON object; anything else is an empty one.
pub fn object(arguments: Value) -> Map<String, Value> {
    match arguments {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The server called as a handler. See the module docs.
#[allow(async_fn_in_trait)]
pub trait Direct {
    /// Call the tool `name` with `arguments`, a JSON object.
    async fn call(&self, name: &str, arguments: Value) -> McpResult<CallToolResult>;
    /// Every tool, as `tools/list` returns them before any visibility rule.
    async fn tools(&self) -> Vec<Tool>;
    /// Read the resource at `uri`.
    async fn read(&self, uri: &str) -> McpResult<ReadResourceResult>;
    /// Every resource, every page.
    async fn resources(&self) -> Vec<Resource>;
    /// Every resource template.
    async fn resource_templates(&self) -> Vec<ResourceTemplate>;
    /// Every prompt.
    async fn prompts(&self) -> Vec<Prompt>;
    /// Get the prompt `name` with `arguments`, a JSON object of strings.
    async fn prompt(&self, name: &str, arguments: Value) -> McpResult<GetPromptResult>;
    /// Ask for completions.
    async fn completions(&self, params: CompleteParams) -> McpResult<CompleteResult>;
}

impl Direct for ObsidianMcpServer {
    async fn call(&self, name: &str, arguments: Value) -> McpResult<CallToolResult> {
        WithTools::call_tool(
            self,
            &CallToolContext::new(context()),
            neutral::CallToolParams::new(name, object(arguments)),
        )
        .await
    }

    async fn tools(&self) -> Vec<Tool> {
        WithTools::list_tools(self, &ListToolsContext::new(context()), ListParams::new())
            .await
            .expect("tools/list")
            .tools
    }

    async fn read(&self, uri: &str) -> McpResult<ReadResourceResult> {
        WithResources::read_resource(
            self,
            &ReadResourceContext::new(context()),
            neutral::ReadResourceParams::new(uri),
        )
        .await
    }

    async fn resources(&self) -> Vec<Resource> {
        let mut resources = Vec::new();
        let mut params = ListParams::new();
        loop {
            let page =
                WithResources::list_resources(self, &ListResourcesContext::new(context()), params)
                    .await
                    .expect("resources/list");
            resources.extend(page.resources);
            match page.next_cursor {
                Some(cursor) => params = ListParams::with_cursor(cursor),
                None => return resources,
            }
        }
    }

    async fn resource_templates(&self) -> Vec<ResourceTemplate> {
        WithResources::list_resource_templates(
            self,
            &ListResourceTemplatesContext::new(context()),
            ListParams::new(),
        )
        .await
        .expect("resources/templates/list")
        .resource_templates
    }

    async fn prompts(&self) -> Vec<Prompt> {
        WithPrompts::list_prompts(self, &ListPromptsContext::new(context()), ListParams::new())
            .await
            .expect("prompts/list")
            .prompts
    }

    async fn prompt(&self, name: &str, arguments: Value) -> McpResult<GetPromptResult> {
        let arguments: BTreeMap<String, String> = object(arguments)
            .into_iter()
            .map(|(key, value)| match value {
                Value::String(text) => (key, text),
                other => (key, other.to_string()),
            })
            .collect();
        WithPrompts::get_prompt(
            self,
            &GetPromptContext::new(context()),
            neutral::GetPromptParams::new(name, arguments),
        )
        .await
    }

    async fn completions(&self, params: CompleteParams) -> McpResult<CompleteResult> {
        WithCompletions::complete(self, &CompleteContext::new(context()), params).await
    }
}

/// What a client session saw and how it answers. See the module docs.
#[derive(Default)]
pub struct RecordingSession {
    /// `(method, params)` of every notification, in order.
    pub notifications: Mutex<Vec<(String, Value)>>,
    /// `(method, params)` of every request the server made.
    pub requests: Mutex<Vec<(String, Value)>>,
    /// Whether the client declares elicitation.
    pub elicits: bool,
    /// The answer to an `elicitation/create` request.
    pub elicitation_reply: Mutex<Option<Value>>,
    /// Run once, while the first question is in front of the user, before
    /// it is answered: what another client does meanwhile.
    pub meanwhile: Mutex<Option<futures::future::BoxFuture<'static, ()>>>,
}

impl std::fmt::Debug for RecordingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSession")
            .field("notifications", &self.notifications)
            .field("requests", &self.requests)
            .field("elicits", &self.elicits)
            .finish_non_exhaustive()
    }
}

impl RecordingSession {
    /// A client that declares no capabilities.
    pub fn plain() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A client that can answer form elicitations, with `reply`: an
    /// `elicitation/create` result such as
    /// `{"action": "accept", "content": {"confirm": true}}`.
    pub fn eliciting(reply: Value) -> Arc<Self> {
        Arc::new(Self {
            elicits: true,
            elicitation_reply: Mutex::new(Some(reply)),
            ..Self::default()
        })
    }

    /// Like [`Self::eliciting`], doing `meanwhile` before it answers the
    /// first question.
    pub fn eliciting_after(
        reply: Value,
        meanwhile: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Arc<Self> {
        let session = Self::eliciting(reply);
        *session.meanwhile.lock().unwrap() = Some(Box::pin(meanwhile));
        session
    }

    /// The messages of the questions the user was asked, in order.
    pub fn asked(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "elicitation/create")
            .map(|(_, params)| params["message"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// Connect this session to `server`, built as it is.
    pub async fn connect(self: &Arc<Self>, server: &ObsidianMcpServer) -> Client {
        let builder = server.clone().into_server();
        self.connect_to(server, builder).await
    }

    /// Connect this session to `server`, built by `builder` (one with
    /// visibility rules installed, say).
    pub async fn connect_to(
        self: &Arc<Self>,
        server: &ObsidianMcpServer,
        builder: ServerBuilder<ObsidianMcpServer>,
    ) -> Client {
        self.connect_as(server, builder, ConnectMode::Auto).await
    }

    /// Connect this session to `server`, built by `builder`, on a stateful
    /// revision (2025-11-25), where a client subscribes to a resource.
    pub async fn connect_stateful_to(
        self: &Arc<Self>,
        server: &ObsidianMcpServer,
        builder: ServerBuilder<ObsidianMcpServer>,
    ) -> Client {
        self.connect_as(server, builder, ConnectMode::Stateful)
            .await
    }

    async fn connect_as(
        self: &Arc<Self>,
        server: &ObsidianMcpServer,
        builder: ServerBuilder<ObsidianMcpServer>,
        mode: ConnectMode,
    ) -> Client {
        let runtime = server.runtime(builder);
        let mut client = ClientBuilder::new("turbovault-tests", "1.0.0")
            .with_connect_mode(mode)
            .with_notifications(Recorder(Arc::clone(self)));
        if self.elicits {
            client = client.with_elicitation(Recorder(Arc::clone(self)));
        }
        turbomcp::testing::connect(runtime, client)
            .await
            .expect("client connects")
    }

    /// The notifications with `method` so far.
    pub fn sent(&self, method: &str) -> Vec<Value> {
        self.notifications
            .lock()
            .unwrap()
            .iter()
            .filter(|(sent, _)| sent == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// Wait up to `timeout` for a notification with `method` whose params
    /// satisfy `matches`.
    pub async fn wait_for(
        &self,
        method: &str,
        timeout: Duration,
        matches: impl Fn(&Value) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.sent(method).iter().any(&matches) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

/// The client handlers, recording into the session.
struct Recorder(Arc<RecordingSession>);

#[turbomcp::async_trait]
impl NotificationHandler for Recorder {
    async fn on_notification(&self, method: String, params: Option<Value>) {
        self.0
            .notifications
            .lock()
            .unwrap()
            .push((method, params.unwrap_or(Value::Null)));
    }
}

#[turbomcp::async_trait]
impl ElicitationHandler for Recorder {
    async fn elicit(
        &self,
        _ctx: &HandlerContext,
        request: neutral::ElicitParams,
    ) -> ClientResult<neutral::ElicitOutcome> {
        self.0.requests.lock().unwrap().push((
            "elicitation/create".to_string(),
            serde_json::json!({ "message": request.message }),
        ));
        let meanwhile = self.0.meanwhile.lock().unwrap().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile.await;
        }
        let reply = self
            .0
            .elicitation_reply
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| serde_json::json!({ "action": "cancel" }));
        let action = match reply["action"].as_str() {
            Some("accept") => neutral::ElicitAction::Accept,
            Some("decline") => neutral::ElicitAction::Decline,
            _ => neutral::ElicitAction::Cancel,
        };
        Ok(neutral::ElicitOutcome::new(
            action,
            object(reply.get("content").cloned().unwrap_or(Value::Null)),
        ))
    }
}
