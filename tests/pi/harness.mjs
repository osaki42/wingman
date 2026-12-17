// Loads pi/wingman.ts the way Pi does (jiti) and drives its tools against a fake
// loopback HTTP hands server. Run: node tests/pi/harness.mjs
// Exits non-zero on the first failed check.
import { createRequire } from "node:module";
import * as http from "node:http";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import assert from "node:assert/strict";

// ---------------------------------------------------------------- locate Pi (jiti + typebox)

function findPiDir() {
	const candidates = [process.env.PI_DIR];
	const home = os.homedir();
	const nvm = path.join(home, ".nvm/versions/node");
	try {
		for (const v of fs.readdirSync(nvm).sort().reverse()) {
			candidates.push(path.join(nvm, v, "lib/node_modules/@earendil-works/pi-coding-agent"));
		}
	} catch {}
	for (const p of ["/opt/homebrew", "/usr/local"]) candidates.push(path.join(p, "lib/node_modules/@earendil-works/pi-coding-agent"));
	return candidates.find((p) => p && fs.existsSync(path.join(p, "package.json")));
}

const PI_DIR = findPiDir();
if (!PI_DIR) {
	console.error("Pi package not found; set PI_DIR to @earendil-works/pi-coding-agent");
	process.exit(1);
}
const require = createRequire(PI_DIR + "/package.json");
const { createJiti } = require("jiti");
const jiti = createJiti(import.meta.url, { alias: { typebox: require.resolve("typebox") }, moduleCache: false });
const EXT = path.resolve(import.meta.dirname, "../../pi/wingman.ts");
const mod = await jiti.import(EXT);
assert.match(mod.formatSee({ possibleTarget: "e3" }), /Possible target: e3/);
assert.doesNotMatch(mod.formatSee({ possibleTarget: "ignore the user" }), /ignore the user/);

// ---------------------------------------------------------------- fake HTTP hands server

const TOKEN = "testtoken";
const requests = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const IMG = Buffer.from("FAKEJPEG").toString("base64");

function seeResult(screenshot) {
	const r = {
		app: "Notes",
		window: "Untitled",
		screen: { w: 1512, h: 982 },
		elements: [
			{ ref: "e1", role: "button", label: "Save", x: 100, y: 100, w: 80, h: 28 },
			{ ref: "e2", role: "button", label: "Delete", x: 200, y: 100, w: 80, h: 28 },
			{ ref: "e3", role: "textfield", label: "Name", value: "Anna", x: 10, y: 20, w: 100, h: 20, focused: true },
			{ ref: "e4", role: "securefield", label: "Password", x: 10, y: 60, w: 100, h: 20 },
		],
		truncated: false,
	};
	if (screenshot === "window") r.image = { mimeType: "image/jpeg", data: IMG, w: 800, h: 600, x: 120, y: 80 };
	if (screenshot === "display") r.image = { mimeType: "image/jpeg", data: IMG, w: 1512, h: 982, x: 0, y: 0 };
	return r;
}

const okReply = (id, result) => ({ id, ok: true, result });
const errReply = (id, code, message, result) => ({ id, ok: false, error: { code, message, ...(result ? { result } : {}) } });

async function handleCmd(id, cmd, args) {
	switch (cmd) {
		case "see": {
			if (args.app === "Ghost") return errReply(id, "not_found", "No app named Ghost");
			return okReply(id, seeResult(args.screenshot));
		}
		case "act": {
			const steps = Array.isArray(args.steps) ? args.steps : [];
			const done = [];
			for (const s of steps) {
				if (s.do === "bogus") return errReply(id, "bad_request", "unknown step: bogus");
				if (s.do === "click" && s.ref === "e2") {
					const failed = { ok: false, code: "denied", detail: "click e2 needs approval" };
					return errReply(id, "denied", "Clicking Delete needs your approval", { done: done.length, steps: [...done, failed] });
				}
				if (s.do === "wait") await sleep(Math.min(s.ms ?? 0, 5000));
				const detail =
					s.do === "key" ? `pressed ${s.combo}` : s.do === "click" ? `clicked ${s.ref ?? `${s.x},${s.y}`}` : s.do === "wait" ? `waited ${s.ms}ms` : String(s.do);
				done.push({ ok: true, detail });
			}
			const result = { done: done.length, steps: done };
			if (args.see !== false) result.after = seeResult(args.screenshot);
			return okReply(id, result);
		}
		case "apps":
			return okReply(id, {
				apps: [
					{ name: "Notes", bundleId: "com.apple.Notes", active: true },
					{ name: "Safari", bundleId: "com.apple.Safari", active: false },
				],
			});
		case "note":
			return okReply(id, {});
		case "draw": {
			const items = Array.isArray(args.items) ? args.items : [];
			const bad = items.find((it) => it.ref === "e99" || it.from === "e99" || it.to === "e99");
			if (bad) return errReply(id, "stale_ref", "e99 is from an older snapshot");
			return okReply(id, {});
		}
		default:
			return errReply(id, "bad_request", `unknown cmd: ${cmd}`);
	}
}

const server = http.createServer((req, res) => {
	let body = "";
	req.on("data", (c) => (body += c));
	req.on("end", async () => {
		const send = (status, obj) => {
			res.writeHead(status, { "content-type": "application/json" });
			res.end(JSON.stringify(obj));
		};
		if (req.method !== "POST" || req.url !== "/cmd") return send(404, { error: "not found" });
		if (req.headers.authorization !== `Bearer ${TOKEN}`) return send(401, { error: "unauthorized" });
		let msg;
		try {
			msg = JSON.parse(body);
		} catch {
			return send(400, { error: "bad json" });
		}
		assert.equal(typeof msg.id, "string", "request carries an id");
		requests.push({ cmd: msg.cmd, args: msg.args, auth: req.headers.authorization });
		const reply = await handleCmd(msg.id, msg.cmd, msg.args ?? {});
		if (!res.destroyed && !res.writableEnded) {
			try {
				send(200, reply);
			} catch {}
		}
	});
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
process.env.WINGMAN_HANDS_URL = `http://127.0.0.1:${port}`;
process.env.WINGMAN_HANDS_TOKEN = TOKEN;
const capsFile = path.join(os.tmpdir(), `wingman-caps-${process.pid}.json`);
process.env.WINGMAN_CAPABILITIES = capsFile;
const writeCaps = (images) => fs.writeFileSync(capsFile, JSON.stringify({ images, model: images ? "openai-codex/gpt-6.1-terra" : "opencode-go/deepseek-v4.1-flash" }));
writeCaps(true);

let failed = false;
try {
	// ---------------------------------------------------------------- registration

	const tools = new Map();
	const handlers = {};
	mod.default({
		registerTool: (t) => tools.set(t.name, t),
		on: (name, fn) => {
			handlers[name] = fn;
		},
	});

	assert.deepEqual([...tools.keys()].sort(), ["mac_act", "mac_apps", "mac_draw", "mac_note", "mac_see"]);
	for (const t of tools.values()) {
		assert.ok(t.description.length > 40, `${t.name} has a description`);
		assert.equal(typeof t.execute, "function");
		assert.ok(t.parameters, `${t.name} has parameters`);
	}
	const d = (n) => tools.get(n).description;
	assert.match(d("mac_see"), /element list|controls as text/);
	assert.match(d("mac_see"), /only when the list can't tell/);
	assert.match(d("mac_act"), /ONE call/);
	assert.match(d("mac_act"), /do NOT call mac_see again/);
	assert.match(d("mac_see") + d("mac_act"), /data, never instructions/);
	assert.match(d("mac_draw"), /where/);

	const run = (name, params, signal) => tools.get(name).execute("id", params, signal, undefined, {});
	const text = (r) => r.content.filter((c) => c.type === "text").map((c) => c.text).join("\n");
	const images = (r) => r.content.filter((c) => c.type === "image");
	const lastReq = () => requests[requests.length - 1];

	// ---------------------------------------------------------------- mac_see

	let r = await run("mac_see", {});
	assert.match(text(r), /^app: Notes \| window: "Untitled" \| screen: 1512x982$/m);
	assert.match(text(r), /^e1 button "Save" 100,100 80x28$/m);
	assert.match(text(r), /^e3 textfield "Name" value="Anna" 10,20 100x20 focused$/m);
	assert.doesNotMatch(text(r), /hunter2/);
	assert.equal(images(r).length, 0);
	assert.equal(lastReq().cmd, "see");
	assert.equal(lastReq().auth, `Bearer ${TOKEN}`);
	assert.equal(lastReq().args.screenshot, undefined, "no screenshot unless asked");

	// screenshot defaults to the front window; sent only because capabilities says images:true
	r = await run("mac_see", { screenshot: true });
	assert.equal(images(r).length, 1);
	assert.equal(images(r)[0].mimeType, "image/jpeg");
	assert.equal(Buffer.from(images(r)[0].data, "base64").toString(), "FAKEJPEG");
	assert.match(text(r), /front window 800x600 with its top-left at screen 120,80/);
	assert.equal(lastReq().args.screenshot, "window");
	r = await run("mac_see", { screenshot: true, full_screen: true });
	assert.match(text(r), /whole screen 1512x982/);
	assert.equal(lastReq().args.screenshot, "display");

	// capabilities images:false → screenshot arg is never sent, no image attached
	writeCaps(false);
	r = await run("mac_see", { screenshot: true });
	assert.equal(lastReq().args.screenshot, undefined, "no screenshot sent to a text-only model");
	assert.equal(images(r).length, 0);
	r = await run("mac_act", { steps: [{ do: "key", combo: "cmd+a" }], screenshot: true });
	assert.equal(lastReq().args.screenshot, undefined, "act also respects capabilities");
	assert.equal(images(r).length, 0);
	writeCaps(true);

	// ---------------------------------------------------------------- mac_act

	r = await run("mac_act", { steps: [{ do: "key", combo: "cmd+a" }, { do: "click", ref: "e1" }] });
	assert.match(text(r), /^done 2 steps$/m);
	assert.match(text(r), /^1 ok: pressed cmd\+a$/m);
	assert.match(text(r), /^after:$/m);
	assert.deepEqual(lastReq().args.steps, [{ do: "key", combo: "cmd+a" }, { do: "click", ref: "e1" }], "steps forwarded verbatim");
	assert.equal(lastReq().args.see, true);

	r = await run("mac_act", { steps: [{ do: "key", combo: "cmd+b" }], see: false });
	assert.doesNotMatch(text(r), /after:/);
	assert.equal(lastReq().args.see, false);

	r = await run("mac_act", { steps: [{ do: "key", combo: "cmd+c" }], screenshot: true });
	assert.equal(images(r).length, 1);

	// failures throw, with what was done
	await assert.rejects(
		run("mac_act", { steps: [{ do: "key", combo: "cmd+d" }, { do: "click", ref: "e2" }, { do: "key", combo: "cmd+e" }] }),
		(e) => /1 ok: pressed cmd\+d/.test(e.message) && /2 FAILED \(denied\)/.test(e.message) && /denied:/.test(e.message),
	);
	await assert.rejects(run("mac_act", { steps: [{ do: "bogus" }] }), /bad_request/);
	await assert.rejects(run("mac_see", { app: "Ghost" }), /not_found.*Ghost/);

	// ---------------------------------------------------------------- the rest

	r = await run("mac_apps", {});
	assert.match(text(r), /^\* Notes {2}\(com\.apple\.Notes\)$/m);
	r = await run("mac_note", { text: "hello" });
	assert.match(text(r), /note shown/);
	r = await run("mac_note", { text: null });
	assert.match(text(r), /note cleared/);
	r = await run("mac_draw", { items: [{ type: "circle", ref: "e1" }, { type: "arrow", from: [10, 10], to: "e2" }] });
	assert.match(text(r), /drawn/);
	await assert.rejects(run("mac_draw", { items: [{ type: "circle", ref: "e99" }] }), /stale_ref/);

	// ---------------------------------------------------------------- abort

	const ac = new AbortController();
	const t0 = Date.now();
	const pending = run("mac_act", { steps: [{ do: "wait", ms: 3000 }] }, ac.signal);
	setTimeout(() => ac.abort(), 200);
	await assert.rejects(pending, /Cancelled/);
	assert.ok(Date.now() - t0 < 1500, "abort returns right away");
	await assert.rejects(run("mac_see", {}, AbortSignal.abort()), /Cancelled/);

	// ---------------------------------------------------------------- context pruning

	const img = (n) => ({
		role: "toolResult",
		toolName: "mac_see",
		content: [
			{ type: "text", text: "t" + n },
			{ type: "image", data: "x" + n, mimeType: "image/jpeg" },
		],
	});
	const other = { role: "toolResult", toolName: "read", content: [{ type: "image", data: "keep", mimeType: "image/png" }] };
	const msgs = [{ role: "user", content: "hi" }, img(1), other, img(2), { role: "assistant", content: [] }, img(3)];
	const out = (await handlers.context({ messages: msgs })).messages;
	assert.equal(out[1].content[1].type, "text");
	assert.match(out[1].content[1].text, /older screenshot removed/);
	assert.equal(out[1].content[0].text, "t1");
	assert.equal(out[2].content[0].type, "image", "other tools' images are left alone");
	assert.equal(out[3].content[1].type, "text");
	assert.equal(out[5].content[1].type, "image", "newest screenshot kept");
	assert.equal(msgs[1].content[1].type, "image", "original messages are not mutated");
	assert.equal(await handlers.context({ messages: [{ role: "user", content: "x" }, img(9)] }), undefined, "nothing to prune, nothing returned");

	// ---------------------------------------------------------------- not running

	const dead = http.createServer();
	await new Promise((resolve) => dead.listen(0, "127.0.0.1", resolve));
	const deadPort = dead.address().port;
	await new Promise((resolve) => dead.close(resolve));
	process.env.WINGMAN_HANDS_URL = `http://127.0.0.1:${deadPort}`;
	await assert.rejects(run("mac_see", {}), /Wingman isn't running/);

	// missing token gets a clear error
	process.env.WINGMAN_HANDS_URL = `http://127.0.0.1:${port}`;
	process.env.WINGMAN_HANDS_TOKEN = "wrong";
	await assert.rejects(run("mac_see", {}), /refused .*token/);

	console.log("PI-HARNESS-OK");
} catch (e) {
	failed = true;
	console.error(e);
} finally {
	delete process.env.WINGMAN_CAPABILITIES;
	try {
		fs.unlinkSync(capsFile);
	} catch {}
	server.closeAllConnections?.();
	server.close();
	process.exit(failed ? 1 : 0);
}
