// A page with editable fields for the tests of checked-edit.mjs. It models only
// what that function reads and how Chrome 158 was seen to insert text. It proves
// nothing about Chrome itself: the tests in a real browser do.
export function editPage() {
  const page = { commands: 0, beforeCommand() {}, trusted() {} };
  class Node {
    static ELEMENT_NODE = 1;
    static TEXT_NODE = 3;
    childNodes = [];
    parentNode = null;
    get ownerDocument() { return page.document; }
    get parentElement() { return this.parentNode instanceof HTMLElement ? this.parentNode : null; }
    get isConnected() { return this.getRootNode({ composed: true }) === page.document; }
    getRootNode({ composed = false } = {}) {
      let node = this;
      while (node.parentNode || composed && node.host) node = node.parentNode ?? node.host;
      return node;
    }
    contains(node) { for (; node; node = node.parentNode) if (node === this) return true; return false; }
    remove() { if (this.parentNode) this.parentNode.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1); this.parentNode = null; }
    insert(node, index = this.childNodes.length) { node.remove(); node.parentNode = this; this.childNodes.splice(index, 0, node); return node; }
    querySelectorAll(selector) {
      return this.childNodes.flatMap(node => [...node instanceof HTMLElement && node.matches(selector) ? [node] : [], ...node.querySelectorAll(selector)]);
    }
  }
  class Text extends Node {
    nodeType = 3;
    constructor(data) { super(); this.data = data; }
  }
  class HTMLElement extends Node {
    nodeType = 1;
    #attributes = new Map();
    #listeners = [];
    style = { whiteSpace: "normal", visibility: "visible", opacity: "1" };
    size = { width: 300, height: 40 };
    constructor(localName) { super(); this.localName = localName; }
    get attributes() { return [...this.#attributes]; }
    getAttribute(name) { return this.#attributes.get(name) ?? null; }
    setAttribute(name, value) { this.#attributes.set(name, value); }
    get contentEditable() { const value = this.getAttribute("contenteditable"); return value === null ? "inherit" : value === "" ? "true" : value; }
    get isContentEditable() { return ["true", "plaintext-only"].includes(this.contentEditable) || this.contentEditable === "inherit" && !!this.parentElement?.isContentEditable; }
    getBoundingClientRect() { return this.size; }
    matches(selector) {
      return selector.split(",").some(part => part === ":disabled" ? this.getAttribute("disabled") !== null
        : part.startsWith(".") ? (this.getAttribute("class") ?? "").split(" ").includes(part.slice(1))
          : part.startsWith("[") ? this.getAttribute(part.slice(1, -1)) !== null : part === this.localName);
    }
    closest(selector) { for (let node = this; node; node = node.parentElement) if (node.matches(selector)) return node; return null; }
    listen(type, listener) { this.#listeners.push([type, listener]); }
    fire(event) {
      event.target = this;
      event.composedPath = () => [this];
      for (const [type, listener] of this.#listeners) if (type === event.type) listener(event);
      return event;
    }
    dispatchEvent(event) { page.offered.push(event); return !this.fire(event).defaultPrevented; }
  }
  class Field extends HTMLElement {
    selection = [0, 0, "none"];
    #value = "";
    get value() { return this.#value; }
    set value(value) { this.#value = value; this.selection = [value.length, value.length, "none"]; }
    get selectionStart() { return this.selection[0]; }
    get selectionEnd() { return this.selection[1]; }
    get selectionDirection() { return this.selection[2]; }
    setSelectionRange(start, end, direction = "none") { this.selection = [start, end, direction]; }
    get maxLength() { return Number(this.getAttribute("maxlength") ?? -1); }
    get readOnly() { return this.getAttribute("readonly") !== null; }
    get form() { return this.closest("form"); }
  }
  class HTMLInputElement extends Field { get type() { return this.getAttribute("type") ?? "text"; } }
  class HTMLTextAreaElement extends Field { type = "textarea"; }
  class ShadowRoot extends Node {
    constructor(host, mode) { super(); Object.assign(this, { host, mode, activeElement: null }); }
  }
  class InputEvent {
    isTrusted = false;
    defaultPrevented = false;
    constructor(type, options) { Object.assign(this, { type, ...options }); }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
  }
  class Range {
    setStart(node, offset) { this.startContainer = node; this.startOffset = offset; }
    collapse() { this.endContainer = this.startContainer; this.endOffset = this.startOffset; }
    selectNodeContents(node) { this.setStart(node, 0); this.endContainer = node; this.endOffset = node.childNodes.length; }
  }
  let ranges = [];
  const selection = {
    get rangeCount() { return ranges.length; },
    getRangeAt: index => ranges[index],
    removeAllRanges() { ranges = []; },
    addRange(range) { ranges.push(range); },
    get anchorNode() { return ranges[0]?.startContainer ?? null; },
    get anchorOffset() { return ranges[0]?.startOffset ?? 0; },
    get focusNode() { return ranges[0]?.endContainer ?? null; },
    get focusOffset() { return ranges[0]?.endOffset ?? 0; },
  };
  const trustedInput = (target, inputType) => {
    const event = new InputEvent("input", { inputType, isTrusted: true });
    event.composedPath = () => [target];
    page.trusted(event);
    target.fire(event);
  };
  function insertInField(field, text, inputType) {
    const [start, end] = field.selection;
    field.value = field.value.slice(0, start) + text + field.value.slice(end);
    field.selection = [start + text.length, start + text.length, "none"];
    trustedInput(field, inputType);
  }
  // Chrome writes the first line where the caret is and a div for each further one.
  function insertInHost(host, line, further) {
    const range = ranges[0];
    let { startContainer: parent, startOffset: offset } = range;
    if (range.endContainer !== parent || range.endOffset !== offset) { for (const node of [...host.childNodes]) node.remove(); parent = host; offset = 0; }
    if (further) {
      if (parent instanceof Text) parent = parent.parentNode;
      const div = new HTMLElement("div");
      host.insert(div, parent === host ? host.childNodes.length : host.childNodes.indexOf(parent) + 1);
      div.insert(new HTMLElement("br"));
      [parent, offset] = [div, 0];
    }
    if (line) {
      if (parent instanceof Text) parent.data = parent.data.slice(0, offset) + line + parent.data.slice(offset);
      else {
        if (parent.childNodes[offset]?.localName === "br") parent.childNodes[offset].remove();
        parent = parent.insert(new Text(line), offset);
        offset = 0;
      }
      offset += line.length;
    }
    range.setStart(parent, offset);
    range.collapse();
    trustedInput(host, further ? "insertParagraph" : "insertText");
  }
  page.execCommand = (name, ui, text) => {
    page.commands += 1;
    page.beforeCommand();
    const target = page.document.activeElement;
    for (const [index, line] of text.split("\n").entries()) {
      if (target instanceof Field) {
        if (index) insertInField(target, "\n", "insertLineBreak");
        if (line || !index) insertInField(target, line, "insertText");
      } else if (index || line) insertInHost(target, line, index > 0);
    }
    return true;
  };
  page.document = new Node();
  Object.assign(page.document, { activeElement: null, designMode: "off", hasFocus: () => true, getSelection: () => selection,
    createRange: () => new Range(), execCommand: (...args) => page.execCommand(...args) });
  page.document.body = page.document.insert(new HTMLElement("body"));
  page.offered = [];
  page.selection = selection;
  page.range = (start, startOffset, end = start, endOffset = startOffset) => Object.assign(new Range(), { startContainer: start, startOffset, endContainer: end, endOffset });
  page.element = (tag, attributes = {}, children = []) => {
    const node = new ({ input: HTMLInputElement, textarea: HTMLTextAreaElement }[tag] ?? HTMLElement)(tag);
    for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
    for (const child of children) node.insert(typeof child === "string" ? new Text(child) : child);
    return node;
  };
  page.text = data => new Text(data);
  page.shadow = (host, mode) => new ShadowRoot(host, mode);
  // A focused field in the page.
  page.field = (tag, attributes, children, parent = page.document.body) => {
    const node = parent.insert(page.element(tag, attributes, children));
    page.document.activeElement = node;
    return node;
  };
  // What a person would read in an editable region, a line for each div.
  page.read = node => node instanceof Field ? node.value : node.childNodes.map((child, index) => child instanceof Text ? child.data
    : child.localName === "br" ? "" : `${index ? "\n" : ""}${page.read(child)}`).join("");
  page.globals = { document: page.document, Node, HTMLElement, Element: HTMLElement, HTMLInputElement, HTMLTextAreaElement, ShadowRoot, InputEvent,
    getComputedStyle: node => node.style };
  return page;
}

// The size and line breaks of a real form text.
export const LONG_TEXT = `${"abcdefghij\n".repeat(20)}${"x".repeat(1528)}`;
