use std::{env, fs, path::Path};

use zed_extension_api::{
    self as zed, DebugAdapterBinary, DebugConfig, DebugRequest, DebugScenario, DebugTaskDefinition,
    Result, StartDebuggingRequestArguments, StartDebuggingRequestArgumentsRequest, TaskTemplate,
    Worktree,
    serde_json::{self, Map, Value, json},
};

pub struct Edb;

impl Edb {
    pub const ADAPTER_NAME: &'static str = "erlang-edb";
    pub const LOCATOR_NAME: &'static str = "erlang";

    const VERSION: &'static str = "1.0.0";
    const MINIMUM_OTP_MAJOR: u32 = 28;
    const LAUNCH_TIMEOUT_SECONDS: u32 = 300;
    const NODE_INIT_ENV_VAR: &'static str = "EDB_DAP_NODE_INIT";
    const TEST_PROVIDER_ENV_VAR: &'static str = "ZED_ERLANG_TEST_PROVIDER";
    const TEST_ARGUMENTS_ENV_VAR: &'static str = "ZED_ERLANG_TEST_ARGUMENTS";
    const OTP_RELEASE_EXPRESSION: &'static str =
        r#"io:format("~s", [erlang:system_info(otp_release)]), halt()."#;
    const EVAL_NODE_INIT_EXPRESSION: &'static str = concat!(
        "EdbNodeInit = os:getenv(\"EDB_DAP_NODE_INIT\"), ",
        "{ok, EdbNodeInitTokens, _} = erl_scan:string(EdbNodeInit ++ \".\"), ",
        "{ok, EdbNodeInitExpressions} = erl_parse:parse_exprs(EdbNodeInitTokens), ",
        "{value, _, _} = erl_eval:exprs(EdbNodeInitExpressions, erl_eval:new_bindings())"
    );
    const RUN_TEST_EXPRESSION: &'static str = concat!(
        "Agent = self(), ",
        "Provider = list_to_atom(os:getenv(\"ZED_ERLANG_TEST_PROVIDER\")), ",
        "ProviderArguments = os:getenv(\"ZED_ERLANG_TEST_ARGUMENTS\"), ",
        "spawn(fun() -> ",
        "case catch gen_server:call(Agent, {cmd, default, Provider, ProviderArguments}, infinity) of ",
        "ok -> erlang:halt(0); ",
        "_ -> erlang:halt(1) ",
        "end end)"
    );

    pub fn get_dap_binary(
        adapter_name: &str,
        config: DebugTaskDefinition,
        user_provided_debug_adapter_path: Option<String>,
        worktree: &Worktree,
    ) -> Result<DebugAdapterBinary> {
        Self::ensure_adapter(adapter_name)?;

        let configuration: Value = serde_json::from_str(&config.config)
            .map_err(|error| format!("invalid EDB configuration: {error}"))?;
        let request = Self::dap_request_kind(adapter_name, &configuration)?;
        let configuration = Self::with_defaults(configuration, &request, &worktree.root_path());
        let (command, arguments) =
            match user_provided_debug_adapter_path.filter(|path| !path.is_empty()) {
                Some(path) => (path, vec!["dap".to_string()]),
                None => Self::bundled_adapter(worktree)?,
            };

        Ok(DebugAdapterBinary {
            command: Some(command),
            arguments,
            envs: worktree.shell_env(),
            cwd: Some(worktree.root_path()),
            connection: None,
            request_args: StartDebuggingRequestArguments {
                configuration: configuration.to_string(),
                request,
            },
        })
    }

    pub fn dap_request_kind(
        adapter_name: &str,
        config: &Value,
    ) -> Result<StartDebuggingRequestArgumentsRequest> {
        Self::ensure_adapter(adapter_name)?;

        match config.get("request").and_then(Value::as_str) {
            Some("launch") => Ok(StartDebuggingRequestArgumentsRequest::Launch),
            Some("attach") => Ok(StartDebuggingRequestArgumentsRequest::Attach),
            Some(request) => Err(format!(
                "unsupported EDB request {request:?}; expected `launch` or `attach`"
            )),
            None => Err("missing required `request` field in EDB configuration".to_string()),
        }
    }

    pub fn dap_config_to_scenario(config: DebugConfig) -> Result<DebugScenario> {
        Self::ensure_adapter(&config.adapter)?;

        let adapter_config = match config.request {
            DebugRequest::Launch(launch) => {
                if launch.program.is_empty() {
                    return Err("select a command to launch with EDB".to_string());
                }

                let program = launch.program;
                let program_arguments = launch.args;
                let mut environment = launch
                    .envs
                    .into_iter()
                    .map(|(key, value)| (key, Value::String(value)))
                    .collect::<Map<_, _>>();
                let rebar3_arguments = if Self::is_rebar3_command(&program) {
                    Self::rebar3_debug_command(&program, &program_arguments, &mut environment)
                } else {
                    None
                };
                let uses_node_init_env = rebar3_arguments.is_some();
                let arguments = rebar3_arguments.unwrap_or_else(|| {
                    let mut arguments = vec![program];
                    arguments.extend(program_arguments);
                    arguments
                });
                let edb_config = Self::edb_launch_config(uses_node_init_env);

                json!({
                    "request": "launch",
                    "runInTerminal": {
                        "kind": "integrated",
                        "cwd": launch.cwd.unwrap_or_else(|| "$ZED_WORKTREE_ROOT".to_string()),
                        "args": arguments,
                        "env": environment,
                    },
                    "config": edb_config,
                })
            }
            DebugRequest::Attach(_) => {
                return Err(
                    "EDB attach configurations require a node name; add one to `.zed/debug.json`"
                        .to_string(),
                );
            }
        };

        Ok(DebugScenario {
            label: config.label,
            adapter: config.adapter,
            build: None,
            config: adapter_config.to_string(),
            tcp_connection: None,
        })
    }

    pub fn dap_locator_create_scenario(
        locator_name: &str,
        task: TaskTemplate,
        resolved_label: String,
        debug_adapter_name: &str,
    ) -> Option<DebugScenario> {
        if locator_name != Self::LOCATOR_NAME
            || debug_adapter_name != Self::ADAPTER_NAME
            || !Self::is_debuggable_rebar3_task(&task)
        {
            return None;
        }

        let mut environment = task
            .env
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect::<Map<_, _>>();
        let arguments = Self::rebar3_debug_command(&task.command, &task.args, &mut environment)?;
        let cwd = task.cwd.unwrap_or_else(|| "$ZED_WORKTREE_ROOT".to_string());
        let adapter_config = json!({
            "request": "launch",
            "runInTerminal": {
                "kind": "integrated",
                "title": resolved_label,
                "cwd": cwd,
                "args": arguments,
                "env": environment,
            },
            "config": Self::edb_launch_config(true),
        });

        Some(DebugScenario {
            label: resolved_label,
            adapter: debug_adapter_name.to_string(),
            build: None,
            config: adapter_config.to_string(),
            tcp_connection: None,
        })
    }

    fn ensure_adapter(adapter_name: &str) -> Result<()> {
        if adapter_name == Self::ADAPTER_NAME {
            Ok(())
        } else {
            Err(format!("unknown debug adapter: {adapter_name}"))
        }
    }

    fn with_defaults(
        mut configuration: Value,
        request: &StartDebuggingRequestArgumentsRequest,
        worktree_root: &str,
    ) -> Value {
        if let Some(fields) = configuration.as_object_mut() {
            match request {
                StartDebuggingRequestArgumentsRequest::Launch => {
                    for launch_mode in ["runInTerminal", "run"] {
                        if let Some(Value::Object(launch_options)) = fields.get_mut(launch_mode) {
                            launch_options
                                .entry("cwd")
                                .or_insert_with(|| json!(worktree_root));
                        }
                    }
                    if let Value::Object(config) =
                        fields.entry("config").or_insert_with(|| json!({}))
                    {
                        config
                            .entry("nameDomain")
                            .or_insert_with(|| json!("shortnames"));
                    }
                }
                StartDebuggingRequestArgumentsRequest::Attach => {
                    if let Value::Object(config) =
                        fields.entry("config").or_insert_with(|| json!({}))
                    {
                        config.entry("cwd").or_insert_with(|| json!(worktree_root));
                    }
                }
            }
        }

        configuration
    }

    fn bundled_adapter(worktree: &Worktree) -> Result<(String, Vec<String>)> {
        if matches!(zed::current_platform(), (zed::Os::Windows, _)) {
            return Err(
                "EDB releases do not support Windows yet; set `dap.erlang-edb.binary` to an EDB executable you built"
                    .to_string(),
            );
        }

        let otp_major = Self::active_otp_major(worktree)?;
        let relative_escript_path = Self::bundled_escript_path(otp_major).ok_or_else(|| {
            format!(
                "EDB requires Erlang/OTP {} or newer; the active `erl` reports OTP {otp_major}",
                Self::MINIMUM_OTP_MAJOR
            )
        })?;
        let escript = worktree.which("escript").ok_or_else(|| {
            "EDB requires `escript` from the active Erlang/OTP installation on PATH".to_string()
        })?;

        if !Path::new(&relative_escript_path).is_file() {
            Self::download_release()?;
            if !Path::new(&relative_escript_path).is_file() {
                return Err(format!(
                    "the EDB {} release does not contain {relative_escript_path}",
                    Self::VERSION
                ));
            }
        }

        let edb = env::current_dir()
            .map_err(|error| format!("failed to resolve the extension directory: {error}"))?
            .join(&relative_escript_path);
        Ok((
            escript,
            vec![edb.to_string_lossy().to_string(), "dap".to_string()],
        ))
    }

    fn active_otp_major(worktree: &Worktree) -> Result<u32> {
        if worktree.which("erl").is_none() {
            return Err(format!(
                "EDB requires Erlang/OTP {} or newer, but `erl` was not found on PATH",
                Self::MINIMUM_OTP_MAJOR
            ));
        }

        let output = zed::process::Command::new("erl")
            .args(["-noshell", "-eval", Self::OTP_RELEASE_EXPRESSION])
            .envs(worktree.shell_env())
            .output()
            .map_err(|error| format!("failed to detect the Erlang/OTP version: {error}"))?;

        if output.status != Some(0) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "failed to detect the Erlang/OTP version with `erl`: {}",
                stderr.trim()
            ));
        }

        let release = String::from_utf8(output.stdout)
            .map_err(|error| format!("`erl` returned an invalid OTP version: {error}"))?;
        Self::otp_major_version(&release)
            .ok_or_else(|| format!("could not parse Erlang/OTP release {release:?}"))
    }

    fn otp_major_version(release: &str) -> Option<u32> {
        release.trim().split('.').next()?.parse().ok()
    }

    fn release_dir() -> String {
        format!("edb-{}", Self::VERSION)
    }

    fn bundled_escript_path(otp_major: u32) -> Option<String> {
        let otp_dir = match otp_major {
            major if major < Self::MINIMUM_OTP_MAJOR => return None,
            28 => "otp-28",
            _ => "otp-29",
        };

        Some(format!(
            "{}/edb-{}/{otp_dir}/edb",
            Self::release_dir(),
            Self::VERSION
        ))
    }

    fn download_release() -> Result<()> {
        let release_dir = Self::release_dir();
        let url = format!(
            "https://github.com/WhatsApp/edb/releases/download/{0}/edb-{0}.tar.gz",
            Self::VERSION
        );

        zed::download_file(&url, &release_dir, zed::DownloadedFileType::GzipTar)
            .map_err(|error| format!("failed to download EDB {}: {error}", Self::VERSION))?;
        Self::remove_outdated_releases(&release_dir);
        Ok(())
    }

    fn remove_outdated_releases(current_release_dir: &str) {
        let Ok(entries) = fs::read_dir(".") else {
            return;
        };
        let names = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>();

        for name in Self::outdated_release_dirs(&names, current_release_dir) {
            fs::remove_dir_all(name).ok();
        }
    }

    fn outdated_release_dirs<'a>(names: &'a [String], current_release_dir: &str) -> Vec<&'a str> {
        names
            .iter()
            .map(String::as_str)
            .filter(|name| name.starts_with("edb-") && *name != current_release_dir)
            .collect()
    }

    fn is_rebar3_command(command: &str) -> bool {
        Path::new(command)
            .file_stem()
            .and_then(|name| name.to_str())
            == Some("rebar3")
    }

    fn is_debuggable_rebar3_task(task: &TaskTemplate) -> bool {
        Self::is_rebar3_command(&task.command)
            && Self::rebar3_provider(&task.args)
                .is_some_and(|(provider, _)| matches!(provider, "shell" | "eunit" | "ct"))
    }

    fn rebar3_provider(arguments: &[String]) -> Option<(&str, &[String])> {
        if arguments.first().is_some_and(|argument| argument == "as") {
            Some((arguments.get(2)?.as_str(), arguments.get(3..)?))
        } else {
            Some((arguments.first()?.as_str(), arguments.get(1..)?))
        }
    }

    fn rebar3_debug_command(
        command: &str,
        arguments: &[String],
        environment: &mut Map<String, Value>,
    ) -> Option<Vec<String>> {
        let (provider, provider_arguments) = Self::rebar3_provider(arguments)?;
        let mut launch_arguments = vec![
            command.to_string(),
            "as".to_string(),
            "test".to_string(),
            "shell".to_string(),
        ];

        match provider {
            "shell" => {
                launch_arguments.push(format!("--eval={}", Self::EVAL_NODE_INIT_EXPRESSION));
                launch_arguments.extend(provider_arguments.iter().cloned());
            }
            "eunit" | "ct" => {
                environment.insert(
                    Self::TEST_PROVIDER_ENV_VAR.to_string(),
                    Value::String(provider.to_string()),
                );
                environment.insert(
                    Self::TEST_ARGUMENTS_ENV_VAR.to_string(),
                    Value::String(provider_arguments.join(" ")),
                );
                launch_arguments.push(format!(
                    "--eval={}, {}",
                    Self::EVAL_NODE_INIT_EXPRESSION,
                    Self::RUN_TEST_EXPRESSION
                ));
            }
            _ => return None,
        }

        Some(launch_arguments)
    }

    fn edb_launch_config(uses_node_init_env: bool) -> Value {
        let mut config = json!({
            "nameDomain": "shortnames",
            "timeout": Self::LAUNCH_TIMEOUT_SECONDS,
        });
        if uses_node_init_env {
            config["nodeInitCodeInEnvVar"] = json!(Self::NODE_INIT_ENV_VAR);
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use zed_extension_api::{AttachRequest, LaunchRequest};

    use super::*;

    fn rebar3_task(label: &str, args: &[&str]) -> TaskTemplate {
        TaskTemplate {
            label: label.to_string(),
            command: "rebar3".to_string(),
            args: args.iter().map(|argument| argument.to_string()).collect(),
            env: vec![],
            cwd: None,
        }
    }

    fn located_config(task: TaskTemplate) -> Result<Value> {
        let label = task.label.clone();
        let scenario =
            Edb::dap_locator_create_scenario(Edb::LOCATOR_NAME, task, label, Edb::ADAPTER_NAME)
                .ok_or_else(|| "the task should produce an EDB scenario".to_string())?;
        serde_json::from_str(&scenario.config)
            .map_err(|error| format!("invalid generated EDB configuration: {error}"))
    }

    fn launch_config(program: &str, args: &[&str]) -> DebugConfig {
        DebugConfig {
            label: "Launch".to_string(),
            adapter: Edb::ADAPTER_NAME.to_string(),
            request: DebugRequest::Launch(LaunchRequest {
                program: program.to_string(),
                cwd: Some("/projects/app".to_string()),
                args: args.iter().map(|argument| argument.to_string()).collect(),
                envs: vec![("APP_MODE".to_string(), "debug".to_string())],
            }),
            stop_on_entry: None,
        }
    }

    fn scenario_config(config: DebugConfig) -> Result<Value> {
        let scenario = Edb::dap_config_to_scenario(config)?;
        serde_json::from_str(&scenario.config)
            .map_err(|error| format!("invalid generated EDB configuration: {error}"))
    }

    #[test]
    fn parses_otp_major_versions() {
        assert_eq!(Edb::otp_major_version("29"), Some(29));
        assert_eq!(Edb::otp_major_version(" 29.1 \n"), Some(29));
        assert_eq!(Edb::otp_major_version("28.5"), Some(28));
        assert_eq!(Edb::otp_major_version("OTP 29"), None);
    }

    #[test]
    fn selects_the_bundled_escript_for_the_otp_release() {
        assert_eq!(Edb::bundled_escript_path(27), None);
        assert_eq!(
            Edb::bundled_escript_path(28).as_deref(),
            Some("edb-1.0.0/edb-1.0.0/otp-28/edb")
        );
        assert_eq!(
            Edb::bundled_escript_path(29).as_deref(),
            Some("edb-1.0.0/edb-1.0.0/otp-29/edb")
        );
        assert_eq!(
            Edb::bundled_escript_path(30).as_deref(),
            Some("edb-1.0.0/edb-1.0.0/otp-29/edb")
        );
    }

    #[test]
    fn removes_only_outdated_edb_releases() {
        let names = [
            "edb-1.0.0",
            "edb-src-301739580fd2f768235a13599b6f9aa8c58acb05-otp-29",
            "edb-0.9.0",
            "elp-v2026.1.0-otp-28.5",
            "erlang-ls-1.1.0-otp-28",
        ]
        .map(String::from);

        assert_eq!(
            Edb::outdated_release_dirs(&names, "edb-1.0.0"),
            [
                "edb-src-301739580fd2f768235a13599b6f9aa8c58acb05-otp-29",
                "edb-0.9.0"
            ]
        );
    }

    #[test]
    fn determines_dap_request_kind() {
        assert_eq!(
            Edb::dap_request_kind(Edb::ADAPTER_NAME, &json!({ "request": "launch" })),
            Ok(StartDebuggingRequestArgumentsRequest::Launch)
        );
        assert_eq!(
            Edb::dap_request_kind(Edb::ADAPTER_NAME, &json!({ "request": "attach" })),
            Ok(StartDebuggingRequestArgumentsRequest::Attach)
        );
        assert_eq!(
            Edb::dap_request_kind(Edb::ADAPTER_NAME, &json!({})),
            Err("missing required `request` field in EDB configuration".to_string())
        );
    }

    #[test]
    fn fills_in_missing_launch_settings() {
        let configuration = Edb::with_defaults(
            json!({ "request": "launch", "runInTerminal": { "args": ["erl"] } }),
            &StartDebuggingRequestArgumentsRequest::Launch,
            "/projects/app",
        );

        assert_eq!(configuration["runInTerminal"]["cwd"], "/projects/app");
        assert_eq!(
            configuration["config"],
            json!({ "nameDomain": "shortnames" })
        );
    }

    #[test]
    fn keeps_explicit_launch_settings() {
        let configuration = json!({
            "request": "launch",
            "run": { "cwd": "/projects/app/apps/web", "args": ["/usr/local/bin/erl"] },
            "config": { "nameDomain": "longnames", "timeout": 5 },
        });

        assert_eq!(
            Edb::with_defaults(
                configuration.clone(),
                &StartDebuggingRequestArgumentsRequest::Launch,
                "/projects/app",
            ),
            configuration
        );
    }

    #[test]
    fn fills_in_missing_attach_settings() {
        let configuration = Edb::with_defaults(
            json!({ "request": "attach", "config": { "node": "devel@localhost" } }),
            &StartDebuggingRequestArgumentsRequest::Attach,
            "/projects/app",
        );

        assert_eq!(
            configuration["config"],
            json!({ "node": "devel@localhost", "cwd": "/projects/app" })
        );
    }

    #[test]
    fn keeps_explicit_attach_settings() {
        let configuration = json!({
            "request": "attach",
            "config": { "node": "devel@localhost", "cwd": "/projects/app/apps/web" },
        });

        assert_eq!(
            Edb::with_defaults(
                configuration.clone(),
                &StartDebuggingRequestArgumentsRequest::Attach,
                "/projects/app",
            ),
            configuration
        );
    }

    #[test]
    fn launch_expressions_read_the_configured_environment_variables() {
        assert!(
            Edb::EVAL_NODE_INIT_EXPRESSION
                .contains(&format!("os:getenv(\"{}\")", Edb::NODE_INIT_ENV_VAR))
        );
        assert!(
            Edb::RUN_TEST_EXPRESSION
                .contains(&format!("os:getenv(\"{}\")", Edb::TEST_PROVIDER_ENV_VAR))
        );
        assert!(
            Edb::RUN_TEST_EXPRESSION
                .contains(&format!("os:getenv(\"{}\")", Edb::TEST_ARGUMENTS_ENV_VAR))
        );
    }

    #[test]
    fn creates_debug_scenarios_for_rebar3_shell_tasks() -> Result<()> {
        let config = located_config(rebar3_task("Rebar3: Shell", &["shell"]))?;

        assert_eq!(config["request"], "launch");
        assert_eq!(config["runInTerminal"]["title"], "Rebar3: Shell");
        assert_eq!(config["runInTerminal"]["cwd"], "$ZED_WORKTREE_ROOT");
        assert_eq!(
            config["runInTerminal"]["args"],
            json!([
                "rebar3",
                "as",
                "test",
                "shell",
                format!("--eval={}", Edb::EVAL_NODE_INIT_EXPRESSION)
            ])
        );
        assert_eq!(
            config["config"],
            json!({
                "nameDomain": "shortnames",
                "nodeInitCodeInEnvVar": "EDB_DAP_NODE_INIT",
                "timeout": 300,
            })
        );
        Ok(())
    }

    #[test]
    fn creates_debug_scenarios_for_rebar3_test_tasks() -> Result<()> {
        let config = located_config(rebar3_task(
            "Common Test: Run $ZED_CUSTOM_erlang_module_name:$ZED_CUSTOM_erlang_test_name",
            &[
                "ct",
                "--suite=$ZED_RELATIVE_FILE",
                "--case=$ZED_CUSTOM_erlang_test_name",
            ],
        ))?;

        assert_eq!(
            config["runInTerminal"]["args"],
            json!([
                "rebar3",
                "as",
                "test",
                "shell",
                format!(
                    "--eval={}, {}",
                    Edb::EVAL_NODE_INIT_EXPRESSION,
                    Edb::RUN_TEST_EXPRESSION
                )
            ])
        );
        assert_eq!(
            config["runInTerminal"]["env"],
            json!({
                "ZED_ERLANG_TEST_PROVIDER": "ct",
                "ZED_ERLANG_TEST_ARGUMENTS": "--suite=$ZED_RELATIVE_FILE --case=$ZED_CUSTOM_erlang_test_name",
            })
        );
        assert_eq!(config["config"]["timeout"], 300);
        Ok(())
    }

    #[test]
    fn runs_profiled_rebar3_tests_in_the_test_profile() -> Result<()> {
        let mut task = rebar3_task(
            "EUnit: Run all tests",
            &["as", "test", "eunit", "--module=app_tests"],
        );
        task.env = vec![("APP_MODE".to_string(), "debug".to_string())];
        let config = located_config(task)?;

        assert_eq!(
            config["runInTerminal"]["args"],
            json!([
                "rebar3",
                "as",
                "test",
                "shell",
                format!(
                    "--eval={}, {}",
                    Edb::EVAL_NODE_INIT_EXPRESSION,
                    Edb::RUN_TEST_EXPRESSION
                )
            ])
        );
        assert_eq!(
            config["runInTerminal"]["env"],
            json!({
                "APP_MODE": "debug",
                "ZED_ERLANG_TEST_PROVIDER": "eunit",
                "ZED_ERLANG_TEST_ARGUMENTS": "--module=app_tests",
            })
        );
        Ok(())
    }

    #[test]
    fn ignores_tasks_edb_cannot_debug() {
        let tasks = [
            TaskTemplate {
                label: "Other".to_string(),
                command: "erl".to_string(),
                args: vec![],
                env: vec![],
                cwd: None,
            },
            rebar3_task("Rebar3: Compile", &["compile"]),
            rebar3_task("Rebar3: Run EUnit and Common Test", &["do", "eunit,", "ct"]),
        ];

        for task in tasks {
            let label = task.label.clone();
            assert!(
                Edb::dap_locator_create_scenario(
                    Edb::LOCATOR_NAME,
                    task,
                    label.clone(),
                    Edb::ADAPTER_NAME
                )
                .is_none(),
                "{label} should not produce an EDB scenario"
            );
        }

        assert!(
            Edb::dap_locator_create_scenario(
                Edb::LOCATOR_NAME,
                rebar3_task("Rebar3: Shell", &["shell"]),
                "Rebar3: Shell".to_string(),
                "CodeLLDB",
            )
            .is_none()
        );
    }

    #[test]
    fn converts_launch_configs_to_scenarios() -> Result<()> {
        let config = scenario_config(launch_config("erl", &["-sname", "debuggee"]))?;

        assert_eq!(
            config["runInTerminal"],
            json!({
                "kind": "integrated",
                "cwd": "/projects/app",
                "args": ["erl", "-sname", "debuggee"],
                "env": { "APP_MODE": "debug" },
            })
        );
        assert_eq!(
            config["config"],
            json!({ "nameDomain": "shortnames", "timeout": 300 })
        );

        let rebar3_config = scenario_config(launch_config("rebar3", &["shell"]))?;
        assert_eq!(
            rebar3_config["config"]["nodeInitCodeInEnvVar"],
            "EDB_DAP_NODE_INIT"
        );
        assert_eq!(
            rebar3_config["runInTerminal"]["args"][4],
            format!("--eval={}", Edb::EVAL_NODE_INIT_EXPRESSION)
        );
        Ok(())
    }

    #[test]
    fn rejects_configs_edb_cannot_start() {
        assert_eq!(
            Edb::dap_config_to_scenario(launch_config("", &[]))
                .err()
                .as_deref(),
            Some("select a command to launch with EDB")
        );
        assert_eq!(
            Edb::dap_config_to_scenario(DebugConfig {
                label: "Attach".to_string(),
                adapter: Edb::ADAPTER_NAME.to_string(),
                request: DebugRequest::Attach(AttachRequest {
                    process_id: Some(4242),
                }),
                stop_on_entry: None,
            })
            .err()
            .as_deref(),
            Some("EDB attach configurations require a node name; add one to `.zed/debug.json`")
        );
    }

    #[test]
    fn debug_adapter_schema_requires_a_request() -> Result<()> {
        let schema: Value =
            serde_json::from_str(include_str!("../debug_adapter_schemas/erlang-edb.json"))
                .map_err(|error| format!("invalid debug adapter schema: {error}"))?;

        assert_eq!(schema["required"], json!(["request"]));
        Ok(())
    }
}
