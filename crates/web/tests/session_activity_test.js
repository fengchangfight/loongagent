// Purpose: behaviour tests for the web session list, steering and stop controls.
// Serves: docs/design/web-session-activity.md §7 (`node --test` and `cargo test`).
// Design: docs/design/web-session-activity.md §2–§5.
"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const APP_JS = path.join(__dirname, "..", "src", "app.js");

function makeClassList(el) {
  return {
    add(...names) {
      for (const n of names) {
        const parts = new Set(String(el.className || "").split(/\s+/).filter(Boolean));
        parts.add(n);
        el.className = [...parts].join(" ");
      }
    },
    remove(...names) {
      const drop = new Set(names);
      el.className = String(el.className || "")
        .split(/\s+/)
        .filter((p) => p && !drop.has(p))
        .join(" ");
    },
    toggle(name, force) {
      const has = String(el.className || "").split(/\s+/).includes(name);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.add(name);
      if (!want && has) this.remove(name);
      return want;
    },
    contains(name) {
      return String(el.className || "").split(/\s+/).includes(name);
    },
  };
}

function makeElement(tag) {
  const el = {
    tagName: String(tag || "div").toUpperCase(),
    className: "",
    id: "",
    hidden: false,
    disabled: false,
    textContent: "",
    value: "",
    title: "",
    type: "",
    open: false,
    children: [],
    childNodes: [],
    dataset: {},
    style: {},
    attributes: {},
    listeners: {},
    parentNode: null,
    scrollTop: 0,
    scrollHeight: 0,
    clientHeight: 0,
    focus() {},
    blur() {},
    remove() {
      if (this.parentNode) {
        this.parentNode.children = this.parentNode.children.filter((c) => c !== this);
      }
    },
    appendChild(child) {
      this.children.push(child);
      this.childNodes.push(child);
      child.parentNode = this;
      return child;
    },
    append(...kids) {
      for (const k of kids) this.appendChild(k);
    },
    replaceChildren(...kids) {
      this.children = [];
      this.childNodes = [];
      for (const k of kids) this.appendChild(k);
    },
    insertBefore(node) {
      this.appendChild(node);
      return node;
    },
    setAttribute(k, v) {
      this.attributes[k] = String(v);
    },
    getAttribute(k) {
      return this.attributes[k] ?? null;
    },
    removeAttribute(k) {
      delete this.attributes[k];
    },
    addEventListener(type, fn) {
      (this.listeners[type] ||= []).push(fn);
    },
    removeEventListener() {},
    dispatchEvent(ev) {
      for (const fn of this.listeners[ev.type] || []) fn(ev);
    },
    querySelector(sel) {
      this._qs ||= {};
      if (!this._qs[sel]) {
        const child = makeElement("div");
        child.className = String(sel || "").replace(/^\./, "");
        this._qs[sel] = child;
      }
      return this._qs[sel];
    },
    querySelectorAll() {
      return [];
    },
    closest() {
      return null;
    },
    click() {
      if (typeof this.onclick === "function") {
        this.onclick({ stopPropagation() {}, preventDefault() {} });
      }
      this.dispatchEvent({ type: "click", stopPropagation() {}, preventDefault() {} });
    },
  };
  el.classList = makeClassList(el);
  let html = "";
  Object.defineProperty(el, "innerHTML", {
    get() {
      return html;
    },
    set(v) {
      html = String(v);
      el.children = [];
      el.childNodes = [];
    },
  });
  return el;
}

function findAll(el, pred, out = []) {
  if (pred(el)) out.push(el);
  for (const c of el.children || []) findAll(c, pred, out);
  return out;
}

async function makeHarness(initialWorkspaces = []) {
  const byId = new Map();
  const document = {
    hidden: false,
    visibilityState: "visible",
    body: makeElement("body"),
    documentElement: makeElement("html"),
    createElement: makeElement,
    createTextNode(text) {
      const n = makeElement("#text");
      n.textContent = String(text);
      return n;
    },
    getElementById(id) {
      if (!byId.has(id)) {
        const e = makeElement("div");
        e.id = id;
        byId.set(id, e);
      }
      return byId.get(id);
    },
    querySelector(sel) {
      this._qs ||= {};
      if (!this._qs[sel]) {
        const child = makeElement("div");
        child.className = String(sel || "").replace(/^\./, "");
        this._qs[sel] = child;
      }
      return this._qs[sel];
    },
    querySelectorAll() {
      return [];
    },
    addEventListener() {},
    removeEventListener() {},
  };
  // Build transcript -> messages -> chat chain so scrollDown() works.
  const transcript = document.getElementById("transcript");
  const messages = document.getElementById("messages");
  const chat = document.getElementById("chat");
  messages.appendChild(transcript);
  chat.appendChild(messages);

  const sockets = [];
  class FakeWebSocket {
    constructor(url) {
      this.url = url;
      this.readyState = 0;
      this.sent = [];
      sockets.push(this);
    }
    send(data) {
      const parsed = JSON.parse(data);
      this.sent.push(parsed);
      if (parsed.method === "session.tree") {
        const self = this;
        queueMicrotask(() => {
          self.onmessage?.({
            data: JSON.stringify({
              jsonrpc: "2.0",
              id: parsed.id,
              result: { workspaces: initialWorkspaces, seat: 0 },
            }),
          });
        });
      } else if (parsed.method === "model.list") {
        const self = this;
        queueMicrotask(() => {
          self.onmessage?.({
            data: JSON.stringify({
              jsonrpc: "2.0",
              id: parsed.id,
              result: { models: [] },
            }),
          });
        });
      }
    }
    close() {
      this.readyState = 3;
    }
    respond(index, payload) {
      const req = this.sent[index];
      this.onmessage?.({
        data: JSON.stringify({ jsonrpc: "2.0", id: req.id, ...payload }),
      });
    }
  }
  FakeWebSocket.OPEN = 1;

  const fetchCalls = [];
  let fetchHandler = null;
  const fetchStub = (url, opts) => {
    fetchCalls.push({ url, opts });
    if (fetchHandler) return Promise.resolve(fetchHandler(url, opts));
    return Promise.resolve({
      ok: true,
      type: "basic",
      status: 200,
      redirected: false,
      json: () => Promise.resolve(url.includes("/web-transport") ? { transport: "websocket" } : { interrupted: true, profiles: [] }),
      text: () => Promise.resolve("{}"),
    });
  };

  const intervals = [];
  const context = {
    console: { log() {}, warn() {}, error() {} },
    document,
    window: { addEventListener() {}, matchMedia: () => ({ matches: false, addEventListener() {} }), devicePixelRatio: 1, innerWidth: 1200 },
    location: { protocol: "http:", host: "127.0.0.1:8080", search: "", hash: "", href: "http://127.0.0.1:8080/" },
    navigator: { clipboard: { writeText: async () => {} } },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    sessionStorage: { getItem: () => null, setItem() {} },
    WebSocket: FakeWebSocket,
    EventSource: undefined,
    fetch: fetchStub,
    WebAssembly: undefined,
    marked: undefined,
    DOMPurify: undefined,
    setTimeout: (fn) => setTimeout(fn, 0),
    clearTimeout: (id) => clearTimeout(id),
    setInterval: (fn, ms) => {
      intervals.push(fn);
      return intervals.length;
    },
    clearInterval() {},
    requestAnimationFrame: (fn) => 0,
    cancelAnimationFrame() {},
    URL,
    Blob,
    TextEncoder,
    TextDecoder,
    structuredClone,
    crypto: require("node:crypto").webcrypto,
  };
  context.globalThis = context;
  vm.createContext(context);
  const source = fs.readFileSync(APP_JS, "utf8");
  vm.runInContext(source, context, { filename: "app.js" });

  // Wait for the script's own connect() to create the socket, then fire onopen like a browser.
  for (let i = 0; i < 20 && sockets.length === 0; i++) {
    await new Promise((r) => setImmediate(r));
  }
  const ws = sockets[0];
  assert.ok(ws, "app.js opens a WebSocket on boot");
  ws.readyState = FakeWebSocket.OPEN;
  ws.onopen?.();
  for (let i = 0; i < 10; i++) {
    await new Promise((r) => setImmediate(r));
  }
  context.renderSessions();

  const domObj = vm.runInContext("dom", context);
  const stateObj = vm.runInContext("state", context);
  return {
    context,
    document,
    dom: {
      prompt: domObj.prompt,
      send: domObj.send,
      stop: domObj.stop,
      thinking: domObj.thinking,
      sessionList: domObj.sessionList,
    },
    state: stateObj,
    ws,
    fetchCalls,
    onFetch(fn) {
      fetchHandler = fn;
    },
    rows() {
      return findAll(domObj.sessionList, (e) => e.classList?.contains("session-row"));
    },
    run(code) {
      return vm.runInContext(code, context);
    },
  };
}

function rowFor(h, sid) {
  const rows = h.rows().filter((r) => {
    const title = r.children.find((c) => c.classList?.contains("title"));
    return title && title.textContent;
  });
  // Find by title mapping to session title
  return rows;
}

test("idle session with an open child shows no green dot; busy shows spinner, awaiting approval amber dot, and row stop", async () => {
  const h = await makeHarness([
    {
      index: 0,
      dir: "/ws",
      name: "ws",
      sessions: [
        { id: "s-idle", title: "Idle", running: true, busy: false, turns: 2 },
        { id: "s-busy", title: "Busy", running: true, busy: true, turns: 3 },
        { id: "s-wait", title: "Wait", running: true, busy: true, awaiting_approval: true, turns: 4 },
      ],
    },
  ]);
  h.state.seat = 0;

  const [idle, busy, wait] = h.rows();
  assert.ok(idle && busy && wait, "three session rows rendered");

  assert.ok(!idle.classList.contains("live"), "idle session row must not carry .live green dot");
  assert.equal(findAll(idle, (e) => e.classList?.contains("session-spinner")).length, 0, "idle session has no spinner");
  assert.equal(findAll(idle, (e) => e.classList?.contains("row-stop")).length, 0, "idle session has no row-stop");
  const idleMeta = idle.children.find((c) => c.classList?.contains("meta"));
  assert.ok(!idleMeta.textContent.includes("在线"), "meta must not say 在线: " + idleMeta.textContent);

  assert.equal(findAll(busy, (e) => e.classList?.contains("session-spinner")).length, 1, "busy session has a spinner");
  assert.equal(findAll(busy, (e) => e.classList?.contains("row-stop")).length, 1, "busy session has a row-stop button");
  const busyMeta = busy.children.find((c) => c.classList?.contains("meta"));
  assert.ok(busyMeta.textContent.includes("运行中"), "busy meta says 运行中: " + busyMeta.textContent);

  assert.equal(findAll(wait, (e) => e.classList?.contains("session-waiting")).length, 1, "awaiting approval has amber dot");
  assert.equal(findAll(wait, (e) => e.classList?.contains("session-spinner")).length, 0, "awaiting approval shows amber dot not spinner");
  assert.equal(findAll(wait, (e) => e.classList?.contains("row-stop")).length, 1, "awaiting approval row still has row-stop");
  const waitMeta = wait.children.find((c) => c.classList?.contains("meta"));
  assert.ok(waitMeta.textContent.includes("待审批"), "awaiting meta says 待审批: " + waitMeta.textContent);
});

test("session.activity for another session updates its row immediately; for current session drives Stop and running", async () => {
  const h = await makeHarness([
    {
      index: 0,
      dir: "/ws",
      name: "ws",
      sessions: [
        { id: "s1", title: "One", running: true, busy: false },
        { id: "s2", title: "Two", running: true, busy: false },
      ],
    },
  ]);
  h.state.seat = 0;
  h.state.sessionId = "s1";

  h.ws.onmessage({
    data: JSON.stringify({
      jsonrpc: "2.0",
      method: "session.activity",
      params: { session_id: "s2", running: true, awaiting_approval: false },
    }),
  });
  let [, row2] = h.rows();
  assert.equal(findAll(row2, (e) => e.classList?.contains("session-spinner")).length, 1, "background session s2 shows spinner");
  assert.equal(h.state.sessionId, "s1", "current session does not switch");

  // Awaiting approval event for s2 swaps spinner for amber dot.
  h.ws.onmessage({
    data: JSON.stringify({
      jsonrpc: "2.0",
      method: "session.activity",
      params: { session_id: "s2", running: true, awaiting_approval: true },
    }),
  });
  row2 = h.rows()[1];
  assert.equal(findAll(row2, (e) => e.classList?.contains("session-waiting")).length, 1, "s2 swaps spinner for amber dot");

  // Now current session s1 starts running.
  h.ws.onmessage({
    data: JSON.stringify({
      jsonrpc: "2.0",
      method: "session.activity",
      params: { session_id: "s1", running: true, awaiting_approval: false },
    }),
  });
  assert.equal(h.state.running, true, "state.running becomes true for current session");
  assert.equal(h.dom.stop.hidden, false, "Stop button is visible while current session runs");
  assert.equal(h.dom.thinking.hidden, false, "thinking bar shows");

  // Current session finishes.
  h.ws.onmessage({
    data: JSON.stringify({
      jsonrpc: "2.0",
      method: "session.activity",
      params: { session_id: "s1", running: false, awaiting_approval: false },
    }),
  });
  assert.equal(h.state.running, false, "state.running clears when activity ends");
  assert.equal(h.dom.stop.hidden, true, "Stop button hides when activity ends");
});

test("sending while running steers the live turn over session.steer and keeps the turn running", async () => {
  const h = await makeHarness([
    {
      index: 0,
      dir: "/ws",
      name: "ws",
      sessions: [{ id: "s1", title: "One", running: true, busy: true }],
    },
  ]);
  h.state.seat = 0;
  h.state.sessionId = "s1";
  h.state.running = true;
  h.run("setThinking(true)");
  h.dom.prompt.value = "  先给我结论，再补细节  ";

  const baseCount = h.ws.sent.length;
  const p = h.run("submit()");
  const newSent = h.ws.sent.slice(baseCount);
  assert.equal(newSent.length, 1, "one RPC line sent on submit, got " + JSON.stringify(newSent));
  const req = newSent[0];
  assert.equal(req.method, "session.steer", "mid-turn send must use session.steer, got " + req.method);
  assert.equal(req.params.text, "先给我结论，再补细节");
  assert.equal(req.params.session_id, "s1");

  h.ws.respond(h.ws.sent.indexOf(req), { result: { ok: true } });
  await p;
  assert.equal(h.dom.prompt.value, "", "composer clears after steer is accepted");
  assert.equal(h.state.running, true, "steering does not stop the running turn");
  assert.equal(h.dom.stop.hidden, false, "Stop stays visible after steering");

  // When steer fails, text goes back into the composer and is not lost.
  h.dom.prompt.value = "另一条补充";
  const p2 = h.run("submit()");
  const req2 = h.ws.sent[h.ws.sent.length - 1];
  h.ws.onmessage({ data: JSON.stringify({ jsonrpc: "2.0", id: req2.id, error: { message: "steering is unavailable for this session" } }) });
  await p2;
  assert.equal(h.dom.prompt.value, "另一条补充", "failed steer restores text to composer");
});

test("row stop button interrupts that session via /api/interrupt without switching to it", async () => {
  const h = await makeHarness([
    {
      index: 0,
      dir: "/ws",
      name: "ws",
      sessions: [{ id: "s-other", title: "Other", running: true, busy: true }],
    },
  ]);
  h.state.seat = 0;
  h.state.sessionId = "s-current";
  h.onFetch((url) => ({
    ok: true,
    json: () => Promise.resolve({ interrupted: true, pid: 1234 }),
  }));

  const row = h.rows()[0];
  const stopBtn = findAll(row, (e) => e.classList?.contains("row-stop"))[0];
  assert.ok(stopBtn, "busy row has a stop button");
  stopBtn.click();
  await new Promise((r) => setTimeout(r, 10));

  assert.equal(h.state.sessionId, "s-current", "clicking stop on a background row does not switch chat to it");
  const call = h.fetchCalls.find((c) => String(c.url).includes("/api/interrupt"));
  assert.ok(call, "row stop calls /api/interrupt");
  assert.deepEqual(JSON.parse(call.opts.body), { session_id: "s-other" });
});
