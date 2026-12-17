// Synthetic peer for the native Gemini Live client. Run with the native test binary path.
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { once } from "node:events";
import assert from "node:assert/strict";
const { WebSocketServer } = createRequire(new URL("../../resources/pi/package.json", import.meta.url))("ws");
const server = new WebSocketServer({ host: "127.0.0.1", port: 39461 });
await once(server, "listening");
const events = [];
server.on("connection", (peer, request) => {
    assert.equal(request.headers["x-goog-api-key"], "synthetic");
    let previousFrame;
    const call = (id, action, value) => peer.send(JSON.stringify({
        toolCall: { functionCalls: [{ id, name: "desktop_step", args: { action, value } }] }
    }));
    peer.on("message", data => {
        const message = JSON.parse(data);
        if (message.setup) {
            peer.send(JSON.stringify({ setupComplete: {} }));
            return;
        }
        if (message.toolResponse) {
            const [reply] = message.toolResponse.functionResponses;
            assert.equal(reply.response.ok, true);
            events.push(reply.id);
            if (reply.id === "first") call("second", "type", "Paris");
            else peer.send(JSON.stringify({serverContent: {turnComplete: true}}));
            return;
        }
        const input = message.realtimeInput;
        if (input.text) call("first", "click", "Search");
        events.push(Object.keys(input)[0]);
        if (input.audio) assert.equal(Buffer.from(input.audio.data, "base64").length, 3200);
        if (input.video) {
            assert.equal(Buffer.from(input.video.data, "base64").readUInt16BE(), 0xffd8);
            assert.notEqual(input.video.data, previousFrame);
            previousFrame = input.video.data;
        }
        if (input.activityEnd) {
            const serverContent = { outputTranscription: { text: "Search" }, turnComplete: true };
            peer.send(Buffer.from(JSON.stringify({ serverContent })));
        }
    });
});
try {
    const child = spawn(process.argv[2], ["loopback"], { stdio: "inherit", timeout: 10000 });
    const [code] = await once(child, "exit");
    assert.equal(code, 0);
    assert.deepEqual(events, ["activityStart", "audio", "video", "activityEnd"]);
    events.length = 0;
    const task = spawn(process.argv[2], ["task"], { stdio: "inherit", timeout: 10000 });
    assert.equal((await once(task, "exit"))[0], 0);
    assert.deepEqual(events, ["video", "text", "video", "first", "second"]);
    console.log("LIVE-LOOPBACK-OK");
} finally {
    for (const peer of server.clients) peer.terminate();
    server.close();
}
