//! Arguments of `sych setup`, the first-run configuration of one model.

use clap::ValueEnum;
use sych_core::config::EnvName;

/// Where the model calls of the written config go.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum SetupProvider {
    /// `OpenRouter` with an API key, billed per call
    Openrouter,
    /// The `OpenCode` Go subscription
    OpencodeGo,
    /// A `ChatGPT` subscription through Sign in with `ChatGPT`
    Chatgpt,
    /// The GLM Coding Plan through the Pi CLI
    Glm,
    /// A local OpenAI-compatible server (Ollama, LM Studio, llama.cpp); code stays on this machine
    Local,
}

#[derive(clap::Args)]
pub struct SetupArguments {
    /// Where the model calls go; asked on a terminal when omitted
    #[arg(long, value_enum)]
    pub provider: Option<SetupProvider>,
    /// Model id; `openrouter` and `opencode-go` default to `DeepSeek` V4.1 Flash
    #[arg(long)]
    pub model: Option<String>,
    /// Environment variable that holds the API key (for `chatgpt`, the token file path); only its
    /// name is written
    #[arg(long, value_name = "NAME", value_parser = env_name)]
    pub key_env: Option<EnvName>,
    /// Base URL of the local server: a loopback `http://` URL such as `http://127.0.0.1:11434/v1`
    #[arg(long)]
    pub endpoint: Option<String>,
    /// `OpenRouter` upstream provider for a model without known upstreams (repeatable)
    #[arg(long = "upstream", value_name = "SLUG")]
    pub upstreams: Vec<String>,
    /// Price per million input tokens in micro-USD, for a metered model without a known card
    #[arg(long, value_name = "MICRO_USD")]
    pub input_price: Option<u64>,
    /// Price per million output tokens in micro-USD, for a metered model without a known card
    #[arg(long, value_name = "MICRO_USD")]
    pub output_price: Option<u64>,
    /// Subscription fee per month in micro-USD (`opencode-go`, `chatgpt`, `glm`)
    #[arg(long, value_name = "MICRO_USD")]
    pub monthly_fee: Option<u64>,
    /// Answer yes: confirm that extra usage is off for a plan, and check the model with one call
    #[arg(long)]
    pub yes: bool,
    /// Replace an existing config and price catalog, keeping a backup of each
    #[arg(long)]
    pub force: bool,
}

fn env_name(text: &str) -> Result<EnvName, &'static str> {
    EnvName::try_from(text.to_owned())
}
