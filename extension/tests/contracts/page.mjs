// The extension that a recording was made with and is replayed against: this
// extension's own files, on a stand-in for Chrome that shows one small page.
// Everything it answers is fixed, so the same plan always gets the same reply.
import { createHash } from "node:crypto";
import { Agent } from "../../agent.mjs";
import { InteractionEpochs } from "../../epochs.mjs";
import { BrowserEvents } from "../../events.mjs";
import { NativeBridge } from "../../native.mjs";
import { AgentTabs } from "../../tabs.mjs";
import { fakeChrome } from "../fake-chrome.mjs";

// The first contract a store version of the extension had to speak. Services of
// this contract don't name it, so the extension assumes it when none is named.
const UNNAMED_CONTRACT = 40;
const CONNECTION_EPOCH = 50;
const ROUTE = { channel: 2, epoch: 1 };
const HANDED_TAB = 2;
const FRAME = "main";
const TERMINAL = ["completed", "refused", "cancelled", "reply_end"];
// One white pixel in each format a service asked for.
const PICTURES = {
  png: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
  webp: "UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=",
};

const NODES = [
  { id: 1, nodeType: 9, nodeName: "#document", localName: "" },
  { id: 2, parent: 1, localName: "div" },
  { id: 3, parent: 2, localName: "button", attributes: ["type", "button"], role: "button", name: "Go", top: 0 },
  { id: 4, parent: 2, localName: "input", attributes: ["type", "text"], role: "textbox", name: "Message", top: 30 },
  { id: 5, parent: 2, localName: "select", attributes: [], role: "combobox", name: "Platform", top: 60 },
  { id: 6, parent: 5, localName: "option", attributes: ["value", "mac"], role: "option", name: "macOS" },
  // Lies under "Go", so a click on it stops half-way.
  { id: 7, parent: 2, localName: "button", attributes: ["type", "button"], role: "button", name: "Covered", top: 0 },
];
const HEIGHT = 20;
const at = (x, y) => NODES.find(({ top }) => top !== undefined && x >= 0 && x < 60 && y >= top && y < top + HEIGHT) ?? NODES[1];

class Page {
  loader = 1;
  text = "";
  scroll = 0;

  constructor(chrome, tabId) {
    this.chrome = chrome;
    this.tabId = tabId;
  }

  get url() { return this.chrome.tabData.get(this.tabId).url; }
  get frame() { return { id: FRAME, loaderId: `loader-${this.loader}`, url: this.url }; }
  get documentId() { return `document-${this.tabId}-${this.loader}`; }

  async navigate(url) {
    const info = { tabId: this.tabId, frameId: 0, parentFrameId: -1, url };
    this.chrome.webNavigation.onBeforeNavigate.emit(info);
    this.loader++;
    this.text = "";
    this.scroll = 0;
    Object.assign(this.chrome.tabData.get(this.tabId), { url, documentId: this.documentId });
    this.chrome.webNavigation.onCommitted.emit({ ...info, documentId: this.documentId, transitionType: "link" });
    return { frameId: FRAME, loaderId: this.frame.loaderId };
  }

  accessibility() {
    const parts = NODES.filter(({ role }) => role);
    const node = ({ id, role, name }) => ({ nodeId: `ax-${id}`, ignored: false, role: { value: role }, name: { value: name }, backendDOMNodeId: id,
      ...(id === 4 && this.text && { value: { value: this.text } }), ...(id === 5 && { childIds: ["ax-6"] }) });
    return { nodes: [
      { nodeId: "ax-1", ignored: false, role: { value: "RootWebArea" }, name: { value: "Page" }, backendDOMNodeId: 1, frameId: FRAME, childIds: parts.filter(({ id }) => id !== 6).map(({ id }) => `ax-${id}`) },
      ...parts.map(node),
    ] };
  }

  document() {
    return { nodes: NODES.map(({ id, parent, nodeType = 1, localName, nodeName = localName.toUpperCase(), attributes = [] }) => ({
      nodeId: id, ...(parent && { parentId: parent }), backendNodeId: id, nodeType, nodeName, localName, ...(nodeType === 1 && { attributes }),
    })) };
  }

  // The extension's own functions, told apart by what they are for. One this
  // page doesn't know fails the replay instead of getting a guess.
  call({ functionDeclaration: code, arguments: args = [] }) {
    const value = (() => {
      if (code.includes("elementFromPoint")) return at(args[0].value, args[1].value).id === this.resolved;
      if (code.includes("selectionConfirmed")) return { selectionConfirmed: true, value: "mac", selectedIndex: 0 };
      if (code.includes("monaco-editor")) return { kind: "field", empty: this.text === "", selected: true, modifiers: 0 };
      if (code.includes("single_line")) return "single_line";
      if (code.includes("can_step_down")) return "focused";
      return true;
    })();
    return { result: { value } };
  }

  send(method, params) {
    switch (method) {
      case "Page.getNavigationHistory": return { currentIndex: 0, entries: [{ id: this.loader, url: this.url }] };
      case "Page.getFrameTree": return { frameTree: { frame: this.frame } };
      case "Page.navigate": return this.navigate(params.url);
      case "Page.createIsolatedWorld": return { executionContextId: 55 };
      case "Page.captureScreenshot": return { data: PICTURES[params.format] };
      case "Page.getLayoutMetrics": return {
        cssVisualViewport: { offsetX: 0, offsetY: 0, pageX: 0, pageY: this.scroll, clientWidth: 100, clientHeight: 100, scale: 1 },
        cssLayoutViewport: { pageX: 0, pageY: this.scroll, clientWidth: 100, clientHeight: 100 },
        layoutViewport: { pageX: 0, pageY: this.scroll, clientWidth: 100, clientHeight: 100 },
        cssContentSize: { x: 0, y: 0, width: 100, height: 1000 },
      };
      case "Accessibility.getFullAXTree": return this.accessibility();
      case "DOM.getFlattenedDocument": return this.document();
      case "DOM.getOuterHTML": return { outerHTML: "<div><button type=\"button\">Go</button><input type=\"text\"></div>" };
      case "DOM.getContentQuads": {
        const { top = 0 } = NODES.find(({ id }) => id === params.backendNodeId);
        return { quads: [[0, top, 60, top, 60, top + HEIGHT, 0, top + HEIGHT]] };
      }
      case "DOM.scrollIntoViewIfNeeded":
        this.scroll = Math.max(0, Math.min(900, params.rect?.y ?? this.scroll));
        return {};
      case "DOM.resolveNode":
        this.resolved = params.backendNodeId;
        return { object: { objectId: `node-${params.backendNodeId}` } };
      case "DOM.describeNode": {
        const { id, localName } = NODES.find(({ id }) => `node-${id}` === params.objectId);
        return { node: { backendNodeId: id, localName } };
      }
      case "Runtime.evaluate": {
        const point = /\)\((-?[\d.]+),(-?[\d.]+)\)$/.exec(params.expression);
        return { result: point ? { objectId: `node-${at(Number(point[1]), Number(point[2])).id}` } : { value: true } };
      }
      case "Runtime.callFunctionOn": return this.call(params);
      case "Input.insertText": this.text += params.text; return {};
      case "Input.dispatchKeyEvent":
        if (params.type === "char") this.text += params.text;
        if (params.type === "keyDown" && params.key === "Backspace") this.text = "";
        return {};
      case "Accessibility.enable": case "DOM.enable": case "DOM.focus": case "Runtime.enable": case "Page.enable": case "Network.enable":
      case "Fetch.enable": case "Fetch.disable": case "Target.setAutoAttach": case "Emulation.setFocusEmulationEnabled": case "Input.dispatchMouseEvent":
        return {};
      default: throw new Error(`the recorded page has no answer for ${method}`);
    }
  }
}

function pagesOf(chrome) {
  const pages = new Map();
  const page = tabId => pages.get(tabId) ?? pages.set(tabId, new Page(chrome, tabId)).get(tabId);
  chrome.debugger.sendCommand = async ({ tabId }, method, params = {}) => structuredClone(await page(tabId).send(method, params));
  chrome.webNavigation.getAllFrames = async ({ tabId }) => [{ tabId, frameId: 0, parentFrameId: -1, url: page(tabId).url, documentId: page(tabId).documentId }];
  const create = chrome.tabs.create;
  chrome.tabs.create = async options => {
    const tab = await create(options);
    Object.assign(chrome.tabData.get(tab.id), { url: options.url ?? "about:blank", status: "complete" });
    return { ...chrome.tabData.get(tab.id) };
  };
  chrome.tabs.update = async (id, change) => Object.assign(chrome.tabData.get(id), change);
  chrome.windows.update = async (id, change) => ({ id, ...change });
}

// The real extension, connected to a service of `contract`, with one tab that
// the person handed over. `ask` runs one plan as the service does and returns
// every message the extension sent for it.
export async function connect(contract) {
  const chrome = fakeChrome();
  Object.assign(chrome.tabData.get(HANDED_TAB), { url: "https://example.com/", status: "complete" });
  pagesOf(chrome);
  let agent, epochs;
  const tabs = new AgentTabs(chrome, (id, record) => agent?.withdraw(id, record), id => epochs.install(id),
    (removedId, record, addedId) => agent?.replace(addedId, removedId, record));
  // Handles are random; a counter gives the same ones each time.
  let drawn = 0;
  tabs.randomBytes = bytes => bytes.set(createHash("sha256").update(String(drawn++)).digest().subarray(0, bytes.length)) ?? bytes;
  await tabs.ready;
  epochs = new InteractionEpochs(chrome, tabs);
  agent = new Agent(chrome, tabs, epochs);
  new BrowserEvents(chrome, tabs, epochs, agent).listen();
  await tabs.join(HANDED_TAB, "handed");
  await epochs.install(HANDED_TAB);
  const bridge = new NativeBridge(chrome, agent);
  bridge.connect();
  const port = chrome.ports.at(-1);
  const relay = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: CONNECTION_EPOCH, body } });
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: CONNECTION_EPOCH });
  if (contract !== UNNAMED_CONTRACT) relay(0, { type: "contract", revision: contract });

  let next = 1;
  const ask = plan => new Promise((resolve, reject) => {
    const id = next++;
    const replies = [];
    const end = settle => { clearTimeout(timer); port.onPost.removeListener(listen); port.onDisconnect.removeListener(gone); settle(); };
    const listen = ({ message }) => {
      if (message.id !== id) return;
      // As JSON, so that a member JSON leaves out can't make a difference.
      replies.push(JSON.parse(JSON.stringify(message.body)));
      if (message.body.type === "attached") setImmediate(() => relay(id, { type: "dispatch" }));
      if (TERMINAL.includes(message.body.type)) end(() => resolve(replies));
    };
    const gone = () => end(() => reject(new Error(`the extension closed the connection at plan ${id}`)));
    const timer = setTimeout(() => end(() => reject(new Error(`no complete reply to plan ${id}`))), 20000);
    port.onPost.addListener(listen);
    port.onDisconnect.addListener(gone);
    relay(id, { type: "attach", route: ROUTE, command: structuredClone(plan) });
  });
  const close = async () => { bridge.drop(); await bridge.disconnecting; await agent.popupNavigationRules.active?.close(); };
  return { ask, close, connectionEpoch: CONNECTION_EPOCH };
}
