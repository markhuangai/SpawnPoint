use super::*;
use crate::boot::{Auth, Config};
use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{Next, from_fn},
    response::Response,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::*,
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use subtle::ConstantTimeEq;

#[derive(Clone)]
pub struct App {
    pub config: Arc<Config>,
    pub jobs: Arc<jobs::Store>,
    pub client: worker::Client,
}
type Context = RequestContext<RoleServer>;
fn tools() -> Vec<Tool> {
    let mut tools = Vec::new();
    let launch = "reference argv? shell? cwd? grants?";
    for (name, description, fields, read) in [
        (
            "environment",
            "Workspace identity, starting directory, named grants and transfer size",
            "",
            true,
        ),
        ("preview", "Check browser preview availability", "", true),
        (
            "run",
            "Execute argv or shell, wait up to five seconds. Reuse reference on uncertain replies. May delete files or access the network.",
            launch,
            false,
        ),
        (
            "background",
            "Start argv or shell immediately. Reuse reference on retry. May delete files or access the network.",
            launch,
            false,
        ),
        ("job_list", "List jobs after cursor", "cursor?", true),
        ("job_status", "Check job state and exit status", "id", true),
        (
            "job_log",
            "Page stdout or stderr, offset in bytes, data is base64",
            "id stream offset",
            true,
        ),
        ("job_cancel", "Kill the active process group", "id", false),
        (
            "list",
            "List sorted directory entries. Pass next as cursor until null.",
            "path cursor?",
            true,
        ),
        ("read", "Read UTF-8 file", "path", true),
        (
            "search",
            "Find literal text in file, return one-based line numbers. Pass next as cursor until null.",
            "path query cursor?",
            true,
        ),
        (
            "write",
            "Create or replace entire text file",
            "path text",
            false,
        ),
        (
            "edit",
            "Replace one exact unique old section. Reread on mismatch.",
            "path old new",
            false,
        ),
        (
            "upload_start",
            "Stage an upload with total size and SHA-256. Set replace_existing=true to overwrite.",
            "path size sha256 replace_existing?",
            false,
        ),
        (
            "upload_chunk",
            "Write base64 data at decoded byte offset",
            "id offset data",
            false,
        ),
        (
            "upload_finish",
            "Verify and replace destination",
            "id",
            false,
        ),
        (
            "download_start",
            "Open a revision for chunked reads",
            "path",
            false,
        ),
        (
            "download_chunk",
            "Read base64 data at byte offset",
            "id offset",
            true,
        ),
        (
            "transfer_abort",
            "Discard a transfer or release its handle",
            "id",
            false,
        ),
        ("terminal_open", "Start interactive shell", "", false),
        (
            "terminal_read",
            "Read shell output from byte cursor. Use base64 data for lossless output.",
            "id cursor",
            true,
        ),
        (
            "terminal_reattach",
            "Reconnect and read from byte cursor. Use base64 data for lossless output.",
            "id cursor",
            true,
        ),
        (
            "terminal_write",
            "Send text or base64 data. Resume partial writes at the accepted byte count. Never replay uncertain input.",
            "id text? data?",
            false,
        ),
        (
            "terminal_resize",
            "Change terminal dimensions",
            "id rows cols",
            false,
        ),
        (
            "terminal_close",
            "Stop shell and discard terminal",
            "id",
            false,
        ),
    ] {
        let mut props = json!({});
        let mut required = vec![];
        for token in fields.split_whitespace() {
            let k = token.trim_end_matches('?');
            if k == token {
                required.push(k);
            }
            props[k] = match k {
                "replace_existing" => json!({"type":"boolean","default":false}),
                "argv" | "grants" => json!({"type":"array","items":{"type":"string"}}),
                "size" | "offset" | "cursor" | "rows" | "cols" => {
                    json!({"type":"integer","minimum":0})
                }
                _ => json!({"type":"string"}),
            };
        }
        let schema = json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
        let additive = matches!(name, "download_start" | "upload_start");
        let external = matches!(name, "run" | "background" | "job_cancel")
            || name.starts_with("terminal_") && !read;
        tools.push(serde_json::from_value(json!({"name":name,"description":description,"inputSchema":schema,
            "annotations":{"readOnlyHint":read,"destructiveHint":!read && !additive,"idempotentHint":read,
            "openWorldHint":external}})).unwrap());
    }
    tools
}
impl App {
    #[cfg(test)]
    pub fn execute(&self, name: &str, a: V) -> Result<V> {
        self.dispatch(name, a, || false)
    }
    fn dispatch(&self, name: &str, a: V, cancelled: impl Fn() -> bool) -> Result<V> {
        match name {
            "environment" => Ok(
                json!({"workspace":self.jobs.workspace,"home":boot::HOME,"grants":self.config.grants.keys().collect::<Vec<_>>(),"chunk_size":files::CHUNK}),
            ),
            "preview" => Ok(json!({"available":false})),
            "run" | "background" => {
                self.jobs
                    .run(&self.client, name, &a, &self.config.grants, cancelled)
            }
            "job_list" | "job_status" | "job_log" => self.jobs.query(name, &a),
            _ => {
                ensure!(tools().iter().any(|t| t.name == name), "unknown tool");
                self.client.call(name, a)
            }
        }
    }
    fn prefix(&self) -> String {
        format!("spawnpoint://{}/", self.jobs.workspace)
    }
    pub fn resource(&self, uri: &str) -> Result<ReadResourceResponse> {
        let encoded = uri
            .strip_prefix(&self.prefix())
            .ok_or_else(|| anyhow::anyhow!("wrong workspace"))?;
        let path = percent_encoding::percent_decode_str(encoded).decode_utf8()?;
        let mut content = self.client.call("resource", json!({"path":path}))?;
        content["uri"] = json!(uri);
        Ok(serde_json::from_value::<ReadResourceResult>(json!({"contents":[content]}))?.into())
    }
}
impl ServerHandler for App {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: Context,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: Context,
    ) -> Result<CallToolResponse, ErrorData> {
        let app = self.clone();
        let name = request.name.to_string();
        let args = V::Object(request.arguments.unwrap_or_default());
        let start = std::time::Instant::now();
        let key = id();
        let op = if tools().iter().any(|t| t.name == name) {
            name.as_str()
        } else {
            "unknown"
        };
        let requested = args["id"].as_str().and_then(|s| Uuid::parse_str(s).ok());
        let outcome = tokio::task::spawn_blocking({
            let name = name.clone();
            move || app.dispatch(&name, args, || context.ct.is_cancelled())
        })
        .await
        .map_err(|_| ErrorData::internal_error("operation unavailable", None))?;
        let handle = outcome
            .as_ref()
            .ok()
            .and_then(|v| v["id"].as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            .or(requested)
            .unwrap_or_default();
        let code = match &outcome {
            Ok(_) => "ok",
            Err(e) => match e.to_string().as_str() {
                "size or digest mismatch" => "integrity_mismatch",
                "invalid chunk" => "invalid_chunk",
                "reference conflict" => "reference_conflict",
                "unknown transfer" => "unknown_transfer",
                _ => "rejected",
            },
        };
        eprintln!(
            "stage=tool handle={handle} workspace={} request={key} operation={op} elapsed_ms={} code={}",
            self.jobs.workspace,
            start.elapsed().as_millis(),
            code
        );
        Ok(match outcome {
            Ok(mut v) => {
                v["request"] = json!(key);
                CallToolResult::structured(v)
            }
            Err(e) => {
                CallToolResult::structured_error(json!({"error":e.to_string(),"request":key}))
            }
        }
        .into())
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: Context,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(serde_json::from_value(json!({"resourceTemplates":[{"name":"file","uriTemplate":format!("{}{{+path}}",self.prefix())}]})).unwrap())
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: Context,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let app = self.clone();
        tokio::task::spawn_blocking(move || app.resource(&request.uri))
            .await
            .map_err(|_| ErrorData::internal_error("unavailable", None))?
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))
    }
}

async fn auth(config: Arc<Config>, req: Request, next: Next) -> Result<Response, StatusCode> {
    let headers = req.headers();
    if headers.contains_key("origin") {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Auth::Header { name, value } = &config.auth {
        let mut values = headers.get_all(name).iter();
        let actual = values.next().ok_or(StatusCode::UNAUTHORIZED)?;
        if values.next().is_some() || !bool::from(actual.as_bytes().ct_eq(value.as_bytes())) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    Ok(next.run(req).await)
}
pub fn router(app: App) -> Router {
    let config = app.config.clone();
    let settings = StreamableHttpServerConfig::default()
        // The SDK otherwise restricts Host to local addresses by default.
        .disable_allowed_hosts()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let svc: StreamableHttpService<App, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(app.clone()), Default::default(), settings);
    Router::new()
        .route_service("/mcp", svc)
        .layer(from_fn(move |req, next| auth(config.clone(), req, next)))
}
pub fn listen(config: Config, client: worker::Client, jobs: jobs::Store) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
        serve(listener, config, client, jobs).await
    });
    // Do not hold the failed service open for a blocked request.
    runtime.shutdown_background();
    result
}
pub async fn serve(
    listener: tokio::net::TcpListener,
    config: Config,
    client: worker::Client,
    jobs: jobs::Store,
) -> Result<()> {
    let mut disconnected = client.disconnected.clone();
    let app = App {
        config: Arc::new(config),
        client,
        jobs: Arc::new(jobs),
    };
    eprintln!(
        "stage=ready build={} run={} workspace={}",
        env!("CARGO_PKG_VERSION"),
        id(),
        app.jobs.workspace
    );
    tokio::select! {
        _ = disconnected.changed() => bail!("worker_disconnected"),
        result = axum::serve(listener, router(app)).into_future() => Ok(result?),
    }
}
