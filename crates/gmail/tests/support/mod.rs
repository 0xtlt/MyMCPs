//! What the tests share: a connected MCP in front of a fake Gmail.

#![allow(dead_code)]

use mymcps_builtin::{
    BuiltinEnv, BuiltinMcpDefinition, BuiltinProvider, BuiltinResult, BuiltinToolContext,
    BuiltinUploadTarget,
};
use mymcps_core::TestCore;
use mymcps_gmail::testing::{ALL_SCOPES, FakeGmail, gmail_context_with};
use serde_json::Value;

pub fn provider(definition: &BuiltinMcpDefinition) -> &BuiltinProvider<BuiltinToolContext> {
    match definition {
        BuiltinMcpDefinition::Oauth { provider, .. } => provider,
        BuiltinMcpDefinition::Password { .. } => panic!("Gmail signs in with OAuth"),
    }
}

/// A connected Gmail MCP whose requests reach a fake Google.
pub struct Gmail {
    pub fake: FakeGmail,
    pub env: BuiltinEnv,
    pub definition: BuiltinMcpDefinition,
    pub core: TestCore,
}

impl Gmail {
    pub async fn new(fake: FakeGmail) -> Self {
        let core = TestCore::new().await;
        let env = BuiltinEnv::new(core.core.clone()).with_fetcher(fake.fetcher());
        Self {
            fake,
            env,
            definition: mymcps_gmail::definition(),
            core,
        }
    }

    /// Call a tool as the runtime does, with every permission.
    pub async fn call(&self, tool: &str, arguments: Value) -> BuiltinResult<Value> {
        self.call_with(&ALL_SCOPES, tool, arguments).await
    }

    pub async fn call_with(
        &self,
        scopes: &[&str],
        tool: &str,
        arguments: Value,
    ) -> BuiltinResult<Value> {
        let tool = provider(&self.definition)
            .tool(tool)
            .unwrap_or_else(|| panic!("no tool {tool}"));
        tool.run(
            arguments.as_object().cloned().unwrap_or_default(),
            gmail_context_with(self.env.clone(), scopes),
        )
        .await
    }

    /// The message of a call that fails as a tool error.
    pub async fn refusal(&self, tool: &str, arguments: Value) -> String {
        let error = self.call(tool, arguments).await.unwrap_err();
        assert!(error.is_tool_error(), "{error}");
        error.to_string()
    }

    /// Keep a file as if it had been sent to an upload link, and return its upload_id.
    pub async fn upload_file(
        &self,
        filename: &str,
        content: impl Into<Vec<u8>>,
        content_type: Option<&str>,
    ) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let target = BuiltinUploadTarget {
            id: id.clone(),
            filename: filename.to_owned(),
            content_type: content_type.map(str::to_owned),
            max_bytes: 18_000_000,
        };
        let body =
            futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from(content.into()))]);
        self.env
            .uploads
            .save(1, &target, body)
            .await
            .expect("the upload is kept");
        id
    }
}
