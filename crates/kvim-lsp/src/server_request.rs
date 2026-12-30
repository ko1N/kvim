//! The answers to the requests that a server sends to its client.
//!
//! A server that gets no answer to its request can wait for ever, so every
//! conversation answers each one. The editor session and the headless session
//! declare the same client capabilities in one handshake, so both answer
//! through [`answer_server`], and no declared request is refused by one of
//! them. See `docs/language-services.md`.

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::io::AsyncWrite;

use crate::protocol::{LspError, ProtocolWriter, RpcId};

/// The request that creates one work-done progress token.
const PROGRESS_CREATE_METHOD: &str = "window/workDoneProgress/create";

/// The request that asks the client to pull its diagnostics again.
const DIAGNOSTIC_REFRESH_METHOD: &str = "workspace/diagnostic/refresh";

/// The request that asks for workspace settings.
const CONFIGURATION_METHOD: &str = "workspace/configuration";

/// What one answered server request asks its conversation to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerRequest {
    /// The answer completed the request.
    Answered,
    /// The server asked for a new pull of the diagnostics of each document.
    DiagnosticRefresh,
}

/// Answers one request of a server.
///
/// The call accepts the creation of a progress token and a diagnostic refresh,
/// because the handshake declares both. It answers `workspace/configuration`
/// from `settings`, with one value for each item of the request. It reports
/// every other method as unknown. A configuration request without declared
/// settings, and a malformed one, are unknown too, so no server waits.
///
/// # Errors
///
/// Returns the failures of [`ProtocolWriter::notify`].
///
/// # Examples
///
/// ```
/// use kvim_lsp::{ProtocolWriter, RpcId, ServerRequest, answer_server};
/// use serde_json::json;
///
/// let runtime = tokio::runtime::Builder::new_current_thread().build()?;
/// let sent = runtime.block_on(async {
///     let mut sent = Vec::new();
///     let mut writer = ProtocolWriter::new(&mut sent);
///     let params = serde_json::value::to_raw_value(&json!({
///         "items": [{ "section": "lint.run" }]
///     }))
///     .expect("the value serializes");
///     let settings = json!({ "lint": { "run": "onType" } });
///     let asked = answer_server(
///         &mut writer,
///         RpcId::Unsigned(7),
///         "workspace/configuration",
///         Some(&params),
///         Some(&settings),
///     )
///     .await?;
///     assert_eq!(asked, ServerRequest::Answered);
///     Ok::<_, kvim_lsp::LspError>(String::from_utf8(sent).expect("the frame is text"))
/// })?;
/// assert!(sent.ends_with(r#"{"id":7,"jsonrpc":"2.0","result":["onType"]}"#));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub async fn answer_server<W>(
    writer: &mut ProtocolWriter<W>,
    id: RpcId,
    method: &str,
    params: Option<&RawValue>,
    settings: Option<&Value>,
) -> Result<ServerRequest, LspError>
where
    W: AsyncWrite + Unpin,
{
    match method {
        PROGRESS_CREATE_METHOD => writer.accept_server_request(id).await?,
        DIAGNOSTIC_REFRESH_METHOD => {
            writer.accept_server_request(id).await?;
            return Ok(ServerRequest::DiagnosticRefresh);
        }
        CONFIGURATION_METHOD => match configuration(params, settings) {
            Some(answer) => writer.answer_server_request(id, answer).await?,
            None => writer.reject_server_request(id).await?,
        },
        _ => writer.reject_server_request(id).await?,
    }
    Ok(ServerRequest::Answered)
}

/// The wire shape of one workspace configuration request.
#[derive(Debug, Deserialize)]
struct ConfigurationParams {
    /// The requested sections. One request is one bounded message, which
    /// bounds the items.
    items: Vec<ConfigurationItem>,
}

/// The wire shape of one requested configuration section.
#[derive(Debug, Deserialize)]
struct ConfigurationItem {
    /// The section name, which may be absent or empty.
    #[serde(default)]
    section: Option<String>,
}

/// Returns the answer of one configuration request, or `None` when the
/// declaration names no settings or the request has another shape.
fn configuration(params: Option<&RawValue>, settings: Option<&Value>) -> Option<Value> {
    let settings = settings?;
    let params: ConfigurationParams = serde_json::from_str(params?.get()).ok()?;
    Some(Value::Array(
        params
            .items
            .iter()
            .map(|item| configuration_section(settings, item.section.as_deref()))
            .collect(),
    ))
}

/// Returns the declared value of one requested configuration section.
///
/// An absent section and an empty section both name the complete object, which
/// is the shape that the protocol defines. A section that the object does not
/// hold answers the null value.
fn configuration_section(settings: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|section| !section.is_empty()) else {
        return settings.clone();
    };
    let mut value = settings;
    for part in section.split('.') {
        match value.get(part) {
            Some(member) => value = member,
            None => return Value::Null,
        }
    }
    value.clone()
}
