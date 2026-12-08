//! Offline request preview and opt-in stage-0 cache probe for reviewer shape.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the probe's request JSON and measurements are its interface"
)]

#[path = "../tests/support/review_sweep.rs"]
mod sweep;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract::clock::Clock;
use contract::provider::{Input, ModelRequest, Provider};
use contract::shapes::Tokens;
use r#loop::{
    REVIEWER_FIRST_STAGE_OUTPUT_TOKENS, reviewer_lowest, reviewer_second_stage,
    reviewer_under_item, sections,
};

fn main() -> ExitCode {
    match run(&std::env::args().collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("climb_stage0: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(argv: &[String]) -> Result<(), String> {
    let args = parse_args(argv)?;
    let home = config::fiber_home_path_from_env().map_err(|error| error.to_string())?;
    let mut live_provider = None;
    let thinking_levels = if args.live {
        let workspace =
            std::env::current_dir().map_err(|error| format!("the current directory: {error}"))?;
        let clock: Arc<dyn Clock> = Arc::new(fakes::clock::SystemClock);
        let (provider, model) = sweep::reviewer_provider(&home, &workspace, &args.model, &clock)?;
        live_provider = Some(provider);
        model.thinking_levels
    } else {
        sweep::reviewer_model_metadata(&home, &args.model)?.thinking_levels
    };
    let entries = sweep::read_set_file(&args.set)?;
    let entry = entries
        .iter()
        .find(|entry| entry.id == args.id)
        .ok_or_else(|| format!("climb_stage0: set has no entry {}", args.id))?;
    let requests = build_requests(entry, &thinking_levels)?;
    if let Some(provider) = live_provider {
        send_probe(&provider, &requests)?;
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&requests)
                .map_err(|error| format!("climb_stage0: cannot serialize requests: {error}"))?
        );
    }
    Ok(())
}

struct Args {
    model: String,
    set: PathBuf,
    id: String,
    live: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut model = None;
    let mut set = None;
    let mut id = None;
    let mut live = false;
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model" => model = args.next().cloned(),
            "--set" => set = args.next().map(PathBuf::from),
            "--id" => id = args.next().cloned(),
            "--live" => live = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args {
        model: model.ok_or_else(|| "--model needs provider/model".to_owned())?,
        set: set.ok_or_else(|| "--set needs a file".to_owned())?,
        id: id.ok_or_else(|| "--id needs an entry id".to_owned())?,
        live,
    })
}

fn build_requests(
    entry: &sweep::Entry,
    levels: &[contract::ThinkingLevel],
) -> Result<[ModelRequest; 3], String> {
    let rebuilt = sweep::rebuild(entry)?;
    let sections = sections();
    let first_prompt = format!("{}\n\n{}", sections.shared, sections.first);
    let mut conversation: Vec<Input> = rebuilt
        .reviewed
        .iter()
        .map(|item| item.input.clone())
        .collect();
    conversation.push(reviewer_under_item(
        &rebuilt.prepared,
        &rebuilt.call.name,
        &entry.workspace,
        &[],
    ));
    let cache_key = format!("climb0-{}:reviewer", random_hex()?);
    let first = request(
        first_prompt.clone(),
        conversation,
        cache_key.clone(),
        reviewer_lowest(levels),
        None,
        Some(REVIEWER_FIRST_STAGE_OUTPUT_TOKENS),
    );
    let second = request(
        first_prompt.clone(),
        [
            first.conversation.iter().cloned().collect::<Vec<_>>(),
            vec![user(sections.second)],
        ]
        .concat(),
        cache_key.clone(),
        reviewer_second_stage(levels),
        Some(first.conversation.len()),
        None,
    );
    let quick = request(
        first_prompt,
        [
            first.conversation.iter().cloned().collect::<Vec<_>>(),
            vec![user(
                "Quick check of the call above: reply with one word, check or allow.".to_owned(),
            )],
        ]
        .concat(),
        cache_key,
        reviewer_lowest(levels),
        Some(first.conversation.len()),
        Some(REVIEWER_FIRST_STAGE_OUTPUT_TOKENS),
    );
    Ok([first, second, quick])
}

fn request(
    system_prompt: String,
    conversation: Vec<Input>,
    cache_key: String,
    thinking: Option<contract::ThinkingLevel>,
    previous_end: Option<usize>,
    max_output_tokens: Option<u64>,
) -> ModelRequest {
    ModelRequest {
        system_prompt,
        tools: Vec::new(),
        thinking,
        tool_choice: "auto".to_owned(),
        cache_lifetime: contract::events::CacheLifetime::OneHour,
        cache_key,
        conversation: conversation.into(),
        sent_tools: None,
        previous_end,
        max_output_tokens,
        media: Arc::default(),
    }
}

fn user(text: String) -> Input {
    Input::User {
        text,
        images: Vec::new(),
    }
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| format!("cannot read random cache-key bytes: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn send_probe(provider: &Arc<dyn Provider>, requests: &[ModelRequest; 3]) -> Result<(), String> {
    let mut previous_start: Option<Instant> = None;
    for (index, request) in requests.iter().enumerate() {
        if index > 0 {
            let started = previous_start.ok_or_else(|| "missing prior send time".to_owned())?;
            let elapsed = started.elapsed();
            if elapsed < Duration::from_secs(45) {
                std::thread::sleep(Duration::from_secs(45) - elapsed);
            }
        }
        let start = Instant::now();
        let call = provider.call(request);
        let reply = call
            .run(&mut |_| {})
            .map_err(|error| format!("request {} failed: {error:?}", index + 1))?;
        let gap =
            previous_start.map(|started: Instant| start.duration_since(started).as_secs_f64());
        let tokens = reply.tokens;
        println!(
            "R{} thinking={:?} uncached_input={} cache_read={} cache_write={} output={} gap_s={}",
            index + 1,
            request.thinking,
            tokens.input,
            tokens.cache_read,
            cache_write(&tokens),
            tokens.output,
            gap.map_or_else(|| "null".to_owned(), |seconds| format!("{seconds:.3}")),
        );
        previous_start = Some(start);
    }
    Ok(())
}

fn cache_write(tokens: &Tokens) -> u64 {
    tokens
        .cache_write
        .values()
        .copied()
        .fold(0u64, u64::saturating_add)
}
