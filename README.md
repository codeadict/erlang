# Zed Erlang

An [Erlang](https://www.erlang.org/) extension for [Zed](https://zed.dev).

## Debugging with EDB

The extension supports [EDB](https://github.com/WhatsApp/edb), the Erlang step debugger, on macOS and Linux. It needs Erlang/OTP 28 or newer, with `erl` and `escript` on Zed's project PATH, and it works with either Erlang language server.

The first debug session downloads the [EDB 1.0.0 release](https://github.com/WhatsApp/edb/releases/tag/1.0.0), which bundles one build for OTP 28 and another for OTP 29 and newer. Before every session, the extension asks the active `erl` for its OTP release and starts the matching build. The ELP `settings.otp_version` option only chooses an ELP binary and does not change the OTP installation used by EDB.

EDB requires debug information in the modules you want to inspect. For a Rebar3 project, add the following test profile to `rebar.config`:

```erlang
{profiles, [
    {test, [
        {erl_opts, [debug_info, beam_debug_info, beam_debug_stack]}
    ]}
]}.
```

`beam_debug_stack` keeps the values of variables your code no longer uses, at the cost of extra stack space. To turn it off for a single module, add `-compile(no_beam_debug_stack).` to that module.

The Rebar3 shell, EUnit, and Common Test tasks can be launched through Zed's debugger. They are automatically run in the `test` profile so they include the required debug information.

### Debugging a Rebar3 project

Once the `test` profile above is in place, your project is ready to debug. There are no source files, startup hooks, or extra dependencies to add.

Use Zed's **Debug** action on a Rebar3 shell, EUnit test, or Common Test runnable. The extension compiles the project with the `test` profile, connects the debugger, and starts the selected test automatically. Set a breakpoint in your Erlang code and inspect local variables when it pauses. The debugger waits up to five minutes for the node to connect, which leaves room for Rebar3 to fetch and compile dependencies the first time.

EDB doesn't support conditional breakpoints or logpoints yet, so it pauses at them like regular breakpoints.

### Custom launch configuration

Most projects do not need this section. Use `.zed/debug.json` only when you want a named debug scenario, a custom startup command, or an application entry point.

The following configuration opens a debug-enabled Rebar3 shell. When the session starts, EDB stores the code that connects the node to the debugger in `EDB_DAP_NODE_INIT`, and the `sh -c` wrapper hands it to `rebar3 shell` through `--eval`, so keep those parts of the command as shown.

```jsonc
[
  {
    "adapter": "erlang-edb",
    "label": "Launch Rebar3 shell",
    "request": "launch",
    "runInTerminal": {
      "cwd": "$ZED_WORKTREE_ROOT",
      "args": [
        "sh",
        "-c",
        "exec \"$0\" \"$@\" --eval=\"$EDB_DAP_NODE_INIT\"",
        "rebar3",
        "as",
        "test",
        "shell"
      ]
    },
    "config": {
      "nameDomain": "shortnames",
      "nodeInitCodeInEnvVar": "EDB_DAP_NODE_INIT",
      "timeout": 300
    }
  }
]
```

`timeout` is the number of seconds EDB waits for the node to connect, and that includes the time Rebar3 spends compiling. EDB uses 60 seconds when it's missing.

To start your OTP application automatically, add it to the launch command:

```jsonc
"exec \"$0\" \"$@\" --eval=\"$EDB_DAP_NODE_INIT, application:ensure_all_started(my_app).\""
```

Replace `my_app` with your OTP application name. Keep the rest of the command unchanged so the debugger connects before your application starts. For EUnit and Common Test, prefer Zed's generated debug scenarios because they already start the correct Rebar3 provider.

### Attaching to an existing node

To attach to an existing node, start that node with the `+D` emulator flag and use:

```jsonc
[
  {
    "adapter": "erlang-edb",
    "label": "Attach to Erlang node",
    "request": "attach",
    "config": {
      "node": "devel@localhost",
      "cookie": "my-cookie"
    }
  }
]
```

EDB resolves relative source paths against `config.cwd`, which defaults to the worktree root.

### Using your own EDB build

To run a different EDB, such as one you built from source, point Zed's `dap.erlang-edb.binary` setting at its `edb` executable:

```jsonc
{
  "dap": {
    "erlang-edb": {
      "binary": "/path/to/edb"
    }
  }
}
```

The extension runs that executable with the `dap` argument and skips its own OTP check. Zed doesn't pass the `args` or `env` options of this setting to extension debuggers, so put any extra setup in the executable itself. This setting is also the only way to run EDB on Windows, because the EDB releases don't support Windows yet.

### Troubleshooting

Run `dev: open debug adapter logs` from the command palette to see the messages that Zed and EDB exchange. EDB also keeps its own `edb.log` in `~/Library/Logs/edb` on macOS and in `~/.cache/edb/log` on Linux.

## Development

To develop this extension, see the [Developing Extensions](https://zed.dev/docs/extensions/developing-extensions) section of the Zed docs.

## Erlang/OTP version configuration option

By default, the extension downloads a language server binary for the latest supported Erlang/OTP version. The `settings.otp_version` option only selects which OTP-targeted language server binary the extension downloads; it does not configure the OTP installation used by your project or by a custom command.

```jsonc
  // Example for `erlang-ls`
  "lsp": {
    "erlang-ls": {
      "settings": {
        "otp_version": "25"
      }
    }
  }
```

```jsonc
  // Example for `elp`
  "lsp": {
    "elp": {
      "settings": {
        "otp_version": "26.2"
      }
    }
  }
```

**NOTE:** On Windows, the automatic download for `erlang-ls` currently only provides a binary for `Erlang/OTP 26.2.5.3`, so `settings.otp_version` cannot select another version.

### Using a custom `erlang-ls` command

When the automatically selected binary does not match the OTP version you need, especially on Windows when that version is unavailable through automatic downloads, use Zed's generic binary override for the existing `erlang-ls` language server:

```jsonc
{
  "lsp": {
    "erlang-ls": {
      "binary": {
        "path": "C:/Program Files/Erlang OTP/erl-23/bin/escript.exe",
        "arguments": [
          "C:/path/to/compatible/erlang_ls",
          "--transport",
          "stdio"
        ]
      }
    }
  }
}
```

The `binary.path` and `binary.arguments` values override the language server command and arguments. You are responsible for installing or building an `erlang_ls` escript that is compatible with your project's OTP version.
