#!/usr/bin/env node
// Scripted fake Pi for tests: speaks the same JSONL RPC shape as `pi --mode rpc`.
// Usage: node fake_pi.mjs [flags ignored] — stdin: commands, stdout: responses/events.
// Env FAKE_PI_LOG: append every received command (and start/crash markers) as JSON lines.
import * as fs from "node:fs";

const logFile = process.env.FAKE_PI_LOG;
const log = (obj) => {
	if (logFile) fs.appendFileSync(logFile, JSON.stringify(obj) + "\n");
};
const emit = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

log({ started: true, pid: process.pid, argv: process.argv.slice(2) });

let busy = false;
let timers = [];
const clearTimers = () => {
	for (const t of timers) clearTimeout(t);
	timers = [];
};
const later = (ms, fn) => timers.push(setTimeout(fn, ms));

function scriptedReply(msgs, gap) {
	msgs.forEach((delta, i) =>
		later(gap * (i + 1), () =>
			emit({
				type: "message_update",
				usage: { input: 10, output: i + 1, totalTokens: 11 + i },
				assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta },
			}),
		),
	);
	later(gap * (msgs.length + 1), () => {
		emit({
			type: "message_end",
			message: {
				role: "assistant",
				content: [{ type: "text", text: msgs.join("") }],
				stopReason: "stop",
				usage: { input: 10, output: msgs.length, totalTokens: 10 + msgs.length },
			},
		});
		emit({ type: "agent_settled", aborted: false });
		busy = false;
	});
}

function handle(cmd) {
	switch (cmd.type) {
		case "get_state":
			emit({
				id: cmd.id,
				type: "response",
				command: "get_state",
				success: true,
				data: { thinkingLevel: "low", isStreaming: false, steeringMode: "all", followUpMode: "all", sessionId: "fake", autoCompactionEnabled: true, messageCount: 0, pendingMessageCount: 0 },
			});
			break;
		case "get_available_models":
			emit({
				id: cmd.id,
				type: "response",
				command: "get_available_models",
				success: true,
				data: {
					models: [
						{ provider: "opencode-go", id: "deepseek-v4.1-flash", name: "deepseek-v4.1-flash", input: ["text"] },
						{ provider: "openai-codex", id: "gpt-6.1-terra", name: "gpt-6.1-terra", input: ["text", "image"] },
					],
				},
			});
			break;
		case "get_available_thinking_levels":
			emit({ id: cmd.id, type: "response", command: "get_available_thinking_levels", success: true, data: { levels: ["off", "minimal", "low", "medium", "high"] } });
			break;
		case "set_model":
			emit({ id: cmd.id, type: "response", command: "set_model", success: true, data: { provider: cmd.provider, id: cmd.modelId, name: cmd.modelId } });
			break;
		case "set_thinking_level":
			emit({ id: cmd.id, type: "response", command: "set_thinking_level", success: true });
			break;
		case "new_session":
			emit({ id: cmd.id, type: "response", command: "new_session", success: true, data: { cancelled: false } });
			break;
		case "abort":
			clearTimers();
			emit({ id: cmd.id, type: "response", command: "abort", success: true });
			if (busy) {
				busy = false;
				emit({ type: "agent_settled", aborted: true });
			}
			break;
		case "prompt": {
			emit({ id: cmd.id, type: "response", command: "prompt", success: true, data: { disposition: "started" } });
			const text = String(cmd.message ?? "");
			busy = true;
			emit({ type: "agent_start" });
			if (text === "crash") {
				log({ crashing: true });
				later(20, () => process.exit(1));
			} else if (text === "stream") {
				scriptedReply(["Hello", ", ", "world."], 40);
			} else if (text === "slow") {
				scriptedReply(["never ", "finishes"], 5000);
			} else {
				scriptedReply(["Echo: ", text], 20);
			}
			break;
		}
		case "steer":
			emit({ id: cmd.id, type: "response", command: "steer", success: true, data: { disposition: "queued" } });
			break;
		default:
			emit({ id: cmd.id, type: "response", command: String(cmd.type ?? ""), success: false, error: `unknown command: ${cmd.type}` });
	}
}

let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
	buf += chunk;
	let nl;
	while ((nl = buf.indexOf("\n")) >= 0) {
		const line = buf.slice(0, nl).replace(/\r$/, "");
		buf = buf.slice(nl + 1);
		if (!line.trim()) continue;
		let cmd;
		try {
			cmd = JSON.parse(line);
		} catch {
			continue;
		}
		log(cmd);
		handle(cmd);
	}
});
process.stdin.on("end", () => process.exit(0));
