//! Optional provider details for an expanded Agents drawer card. The parent
//! transcript and task stream supply the initial card for every provider.
use crate::{
    SubStatus, SubTool, host,
    json::{Persist, Value},
    persist, persist_enum,
};

/// Provider method taking a serialized [`Request`]. Providers may send
/// several complete snapshots as asynchronous lookups finish.
pub const DETAILS: &str = "agent.child-details";

/// Cancel an outstanding lookup by selection token.
pub const CANCEL: &str = "agent.cancel-child-details";

/// Identifies the selected task and the missing history fields to look up.
#[derive(Default, PartialEq, Clone)]
pub struct Request {
    /// Parent Hal thread ID.
    pub thread: String,
    /// Provider task ID from the task stream.
    pub task: String,
    /// Transcript item that launched the child.
    pub item: u64,
    /// Agents section view requesting the lookup.
    pub view: u64,
    /// Opaque selection token, returned with every snapshot.
    pub token: String,
    /// Look up missing recent tool steps.
    pub steps: bool,
    /// Look up the missing final report.
    pub report: bool,
    /// Whether the task is currently running.
    pub running: bool,
}
persist!(Request { thread, task, item, view, token, steps, report, running });

impl Request {
    /// Decode a provider method call and check that the task belongs to the card.
    pub fn parse(provider: &str, args: &[String]) -> Result<Self, String> {
        let request = args
            .first()
            .and_then(|s| Value::parse(s))
            .and_then(|v| Self::from_json(&v))
            .ok_or("Expected a child detail request")?;
        if host::thread_provider(&request.thread).as_deref() != Some(provider)
            || !host::views().iter().any(|v| {
                v.id == request.view
                    && v.plugin == "hal.agents"
                    && v.surface == "section"
                    && Value::parse(&v.props).is_some_and(|p| {
                        p.get("thread").and_then(Value::as_str) == Some(request.thread.as_str())
                    })
            })
        {
            return Err("The child card is no longer open on this provider".into());
        }
        if !host::thread_tasks(&request.thread)
            .iter()
            .any(|t| t.id == request.task && t.item == Some(request.item))
        {
            return Err("The child task is no longer available".into());
        }
        Ok(request)
    }

    /// Send a replacement snapshot to the drawer that requested it.
    pub fn publish(&self, details: &Details) {
        host::call_plugin(
            "hal.agents",
            "child-details",
            &[self.thread.clone(), self.token.clone(), details.to_json().to_string()],
        );
    }
}

/// Fields the provider can supply in addition to the parent transcript.
/// A path advertises the transcript action. `can_stop` advertises StopTask.
#[derive(Default, Clone)]
pub struct Details {
    /// Model and reasoning effort recovered from the child session.
    pub profile: Option<String>,
    /// File to open for the Transcript action.
    pub path: Option<String>,
    /// Final text or error from the child.
    pub report: Option<String>,
    /// Recent tool steps in chronological order.
    pub steps: Vec<SubTool>,
    /// A background launch receipt that a later final tool result replaces.
    pub launch_receipt: Option<String>,
    /// Recorded token counts for this child.
    pub tokens: Option<Tokens>,
    /// Known charge, including a reported zero.
    pub cost: Option<Cost>,
    /// A provider cost lookup is pending.
    pub reading_cost: bool,
    /// The provider can handle StopTask for this child.
    pub can_stop: bool,
}
persist!(Details {
    profile,
    path,
    report,
    steps,
    launch_receipt,
    tokens,
    cost,
    reading_cost,
    can_stop
});

persist_enum!(SubStatus { Running, Done, Failed });

impl Persist for SubTool {
    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id").and_then(Value::as_str).unwrap_or_default().into(),
            name: value.get("name")?.as_str()?.into(),
            summary: value.get("summary")?.as_str()?.into(),
            status: SubStatus::from_json(value.get("status")?)?,
        })
    }
    fn to_json(&self) -> Value {
        Value::Object(
            [
                ("id".into(), self.id.to_json()),
                ("name".into(), self.name.to_json()),
                ("summary".into(), self.summary.to_json()),
                ("status".into(), self.status.to_json()),
            ]
            .into(),
        )
    }
}

/// Token counts reported for this child, including explicit zero counts.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Tokens {
    /// Total tokens reported.
    pub total: Option<u64>,
    /// Input tokens, including cached input.
    pub input: Option<u64>,
    /// Cached input tokens.
    pub cached: Option<u64>,
    /// Output tokens.
    pub output: Option<u64>,
}
persist!(Tokens { total, input, cached, output });

/// A provider-reported charge in USD or credits, optionally estimated.
#[derive(Default, Clone)]
pub struct Cost {
    /// Nonnegative amount in the reported unit.
    pub amount: f64,
    /// True for credits, false for USD.
    pub credits: bool,
    /// Whether the charge is an estimate.
    pub estimated: bool,
}
impl Persist for Cost {
    fn to_json(&self) -> Value {
        Value::Object(
            [
                ("amount".into(), self.amount.to_json()),
                ("credits".into(), self.credits.to_json()),
                ("estimated".into(), self.estimated.to_json()),
            ]
            .into(),
        )
    }
    fn from_json(value: &Value) -> Option<Self> {
        let amount = value.get("amount")?.as_f64().filter(|n| n.is_finite() && *n >= 0.)?;
        Some(Self {
            amount,
            credits: value.get("credits")?.as_bool()?,
            estimated: value.get("estimated")?.as_bool()?,
        })
    }
}

impl std::fmt::Display for Cost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.credits {
            write!(f, "{:.4} credits", self.amount)?;
        } else {
            write!(f, "${:.4}", self.amount)?;
        }
        if self.estimated {
            f.write_str(" estimated")?;
        }
        Ok(())
    }
}

impl std::fmt::Display for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        if let Some(n) = self.total {
            parts.push(format!("{n} tokens"));
        }
        if let Some(n) = self.input {
            parts.push(match self.cached {
                Some(c) => format!("{n} input ({c} cached)"),
                None => format!("{n} input"),
            });
        } else if let Some(c) = self.cached {
            parts.push(format!("{c} cached"));
        }
        if let Some(n) = self.output {
            parts.push(format!("{n} output"));
        }
        f.write_str(&parts.join(" · "))
    }
}
