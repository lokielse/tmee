//! Claude through Anthropic's own SDK.

use anthropic::types::beta::messages as beta;
use anthropic::types::messages::{EffortLevel, MessageCreateParams, MessageParam, OutputConfig, StopReason};
use anthropic::types::models::ModelListParams;
use anthropic::{Client, Error};

use crate::failure::{CONNECT_TIMEOUT, READ_TIMEOUT, Reported, run};
use crate::provider::{Endpoint, is_loopback};
use crate::{AiError, Cancel, Completion, Request, TextModel};

/// Lets the server answer with a fallback model when the chosen one declines.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub(crate) struct Anthropic(pub Endpoint);

impl TextModel for Anthropic {
    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn generate(&self, req: &Request, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError> {
        let e = &self.0;
        run(cancel, async {
            let client = client(e)?;
            // Text is only passed on once a request was accepted, so a second one starts clean.
            match ask(e, &client, req, true, on_text).await {
                Err(Error::Api(a)) if reported(&a).names("effort") || reported(&a).names("output_config") => ask(e, &client, req, false, on_text).await,
                r => r,
            }
            .map_err(|err| failure(e, &err))?
        })
    }
}

pub(crate) fn models(e: &Endpoint) -> Result<Vec<String>, AiError> {
    run(&Cancel::default(), async {
        let mut pages = client(e)?.models().list(ModelListParams::new()).auto_pager();
        let mut ids = Vec::new();
        while let Some(m) = pages.try_next().await.map_err(|err| failure(e, &err.into()))? {
            ids.push(m.id.to_string());
        }
        Ok(ids)
    })
}

/// Reads nothing from the environment: no key and no address but the ones given.
fn client(e: &Endpoint) -> Result<Client, AiError> {
    let mut b = Client::builder()
        .base_url(&e.base_url)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(e.first_byte_timeout())
        .read_timeout(READ_TIMEOUT)
        .max_redirects(0);
    if is_loopback(&e.base_url) {
        b = b.no_proxy();
    }
    b = match &e.key {
        Some(key) => b.api_key(key.expose()),
        None => b.without_auth(),
    };
    // Its message could name the key.
    b.build().map_err(|_| AiError::NotConfigured(trf!("The base URL or the API key of {name} is not valid. Check them in Settings.", name = e.name)))
}

/// The outer error is the SDK's, the inner one is about how the answer ended.
async fn ask(e: &Endpoint, client: &Client, req: &Request, effort: bool, on_text: &mut dyn FnMut(&str)) -> Result<Result<Completion, AiError>, Error> {
    let max = i64::from(req.max_output_tokens);
    let mut text = String::new();
    // The two APIs have the same shape but different types.
    macro_rules! read {
        ($call:expr, $stop:ty) => {{
            let mut stream = $call.accumulate().await?;
            while let Some(event) = stream.try_next().await? {
                if let Some(t) = event.text_delta() {
                    on_text(t);
                    text += t;
                }
            }
            let message = stream.final_message().await?;
            Ok(match message.stop_reason {
                Some(<$stop>::Refusal) => Err(e.refused()),
                Some(<$stop>::MaxTokens) => Err(e.cut()),
                Some(<$stop>::ModelContextWindowExceeded) => Err(e.cut()),
                _ => e.completed(text, message.model.to_string()),
            })
        }};
    }
    // Gateways rarely know the beta.
    if e.is_official_anthropic() {
        let mut p = beta::MessageCreateParams::new(e.model.as_str(), [beta::BetaMessageParam::user(req.user.as_str())], max)
            .system(req.system.as_str())
            .add_beta(FALLBACK_BETA)
            .fallbacks(beta::BetaFallbacksParam::Default);
        if effort {
            p = p.output_config(beta::BetaOutputConfig::new().effort(beta::BetaEffortLevel::Medium));
        }
        read!(client.beta().messages().create_stream(p), beta::BetaStopReason)
    } else {
        let mut p = MessageCreateParams::new(e.model.as_str(), [MessageParam::user(req.user.as_str())], max).system(req.system.as_str());
        if effort {
            p = p.output_config(OutputConfig::new().effort(EffortLevel::Medium));
        }
        read!(client.messages().create_stream(p), StopReason)
    }
}

fn reported(a: &anthropic::error::ApiError) -> Reported {
    Reported::from_body(a.status().as_u16(), a.raw_body())
}

fn failure(e: &Endpoint, err: &Error) -> AiError {
    match err {
        Error::Api(a) if a.status().is_redirection() => e.redirected(a.header("location")),
        Error::Api(a) => e.reported(&reported(a)),
        Error::Event(ev) => e.reported(&Reported::from_body(0, ev.raw_body())),
        Error::Timeout(t) if !t.is_connect() => e.timed_out(),
        Error::Timeout(_) => e.unreachable(),
        Error::Connection(c) if c.is_connect() => e.unreachable(),
        Error::Connection(_) => e.broken_off(),
        // Only the kind of failure: the details could quote the request.
        _ => AiError::Failed(trf!("{name} sent an answer that Tmee could not read. Check the base URL.", name = e.name)),
    }
}
