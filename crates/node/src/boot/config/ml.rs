//! The ML agent bounds read from the cluster register.

/// What one ML agent run is bounded by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentBounds {
    /// `serverless.ml.agent.max_steps`: the most tools one agent lists.
    pub max_steps: usize,
    /// `serverless.ml.agent.max_calls`: the most calls a whole run makes.
    pub max_calls: u32,
    /// `serverless.ml.agent.max_tokens`: the most tokens a whole run passes.
    pub max_tokens: u64,
}

/// Reads each bound in its range.
pub(super) fn read(
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<AgentBounds, String> {
    let steps = bounded("OSS_ML_AGENT_MAX_STEPS", "10", 1, 1_000)?;
    let calls = bounded("OSS_ML_AGENT_MAX_CALLS", "20", 1, 100_000)?;
    Ok(AgentBounds {
        max_steps: usize::try_from(steps).unwrap_or(10),
        max_calls: u32::try_from(calls).unwrap_or(20),
        max_tokens: bounded("OSS_ML_AGENT_MAX_TOKENS", "100000", 1, 1 << 40)?,
    })
}
