# Wazi Code 0.4 verification notes

## Model context

The default composer returned byte-identical plain input in isolated checks covering multiline text, Unicode, code, mentions and empty text. Selecting a one-time guide added 356 to 462 bytes including the envelope, then the next composition returned to plain input. These are UTF-8 byte counts. Tokens depend on the model. Task guidance already sent can persist in the conversation.

The 14 browser tool definitions, including the two download tools, occupied 4,551 bytes of compact JSON. The previous 12 occupied 5,635. Every previous tool kept its name, input types and required fields. The tools available during a session depend on the engine, OpenCode and permissions.

A controlled comparison used OpenCode CLI 2.6.3 on Linux and an isolated local OpenAI-compatible provider. The same prompt was submitted with and without a local MCP server advertising all 14 browser tools. The user text, 12 initial top-level tools, model and 8,192-token output setting matched. The system message added one line naming the server. This result applies to the tested Code Mode configuration. Other providers or tool integrations can represent tools differently.

## Browser exercise

An isolated scripted provider used OpenCode tool discovery, a local MCP adapter, Wazi's browser handlers and the Linux build of the bundled engine to inspect a page, fill a field, inspect it again, click Apply and read back the result. Additional checks covered links, text pagination, Unicode, stale refs, wrong-session tab IDs and refusal to fill a password field. These were scripted actions on a local page. Real sites can require extra permissions, sign-in, physical input or controls the tools do not support.

## Desktop and services

The optimized Windows build is unsigned. Wine can exercise a compatibility copy of the interface. The Windows Chromium engine did not render under Wine. Native Windows navigation and account sign-ins still require verification. The connector gallery was exercised with public GitHub search and clipboard copying. GitHub and Google credentials were not used.

The closed mention picker's matching behavior was compared on 65,536 short input and picker-state combinations, including Unicode and whitespace. This check covers one input path. It does not measure full frame rate, device-wide latency, live model intelligence or creativity.
