import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import checkedEdit from "../checked-edit.mjs";
import { editPage, LONG_TEXT } from "./edit-page.mjs";
import { sentinel } from "./sentinel-fixture.mjs";

const EDITABLE = { contenteditable: "true" };

// The function as Chrome calls it, beside the extension's real observer.
function fixture() {
  const page = editPage();
  const observer = sentinel({ documentId: "document", globals: page.globals });
  page.trusted = event => observer.event(event);
  const mark = (fields = {}) => {
    const reply = observer.send("mark", { mark: "edit", documentId: "document", expectations: [], edit: true, ...fields });
    return { mark: reply.mark, documentId: reply.documentId, sequence: reply.sequence };
  };
  const edit = (field, text, replace = false, request = mark()) => observer.call(checkedEdit.toString(), field, text, replace, request);
  const history = () => observer.send("sample").interactions;
  return { page, observer, mark, edit, history };
}

const fields = [["textarea", {}], ["div", EDITABLE], ["div", { contenteditable: "plaintext-only" }]];

test("1,748 characters with 20 line breaks go into an empty field in one attributed edit", () => {
  assert.equal(LONG_TEXT.length, 1748);
  assert.equal(LONG_TEXT.split("\n").length, 21);
  for (const [tag, attributes] of fields) for (const children of tag === "div" ? [[], ["br"]] : [[]]) {
    const { page, observer, edit, history } = fixture();
    const field = page.field(tag, attributes, children.map(name => page.element(name)));
    let inputs = 0;
    field.listen("input", event => { if (event.isTrusted) inputs++; });
    assert.equal(edit(field, LONG_TEXT), "verified");
    assert.equal(page.read(field), LONG_TEXT);
    assert.equal(page.commands, 1);
    assert.deepEqual(page.offered.map(({ type, data, inputType, isTrusted, cancelable, bubbles, composed }) => [type, data, inputType, isTrusted, cancelable, bubbles, composed]),
      [["beforeinput", LONG_TEXT, "insertText", false, true, true, true]]);
    assert.ok(inputs >= 21, "Chrome sends an input for every line");
    assert.deepEqual(history().map(({ kind, agent }) => [kind, agent]), [["input", "edit"]]);
    assert.ok(!JSON.stringify([history(), observer.messages]).includes("abcdefghij"));
    for (const type of ["keydown", "beforeinput", "input"]) {
      observer.event({ type, isTrusted: true, inputType: "insertText", target: field, composedPath: () => [field] });
      assert.equal(history().at(-1).agent, undefined, `the person's ${type} right after the edit`);
    }
  }
});

test("the text is added after the old text or replaces it", () => {
  for (const [tag, attributes] of [...fields, ["input", { type: "text" }], ["input", { type: "search" }]]) {
    for (const replace of [false, true]) {
      const { page, edit } = fixture();
      const field = page.field(tag, attributes, tag === "div" ? ["old"] : []);
      if (tag !== "div") { field.value = "old"; field.setSelectionRange(1, 2, "backward"); }
      else page.selection.addRange(page.range(field.childNodes[0], 1, field.childNodes[0], 2));
      const text = "né 👩‍👩‍👧 中";
      assert.equal(edit(field, text, replace), "verified", `${tag} ${replace}`);
      assert.equal(page.read(field), replace ? text : `old${text}`);
      assert.equal(page.commands, 1);
    }
  }
});

test("text is added to the last line of an editable region with lines", () => {
  for (const [children, expected] of [
    [page => ["one", page.element("div", {}, ["two"])], "one\ntwo+\nmore"],
    [page => ["one", page.element("div", {}, [page.element("br")])], "one\n+\nmore"],
    [page => ["one", page.element("br")], "one+\nmore"],
  ]) {
    const { page, edit } = fixture();
    const field = page.field("div", EDITABLE);
    for (const child of children(page)) field.insert(typeof child === "string" ? page.text(child) : child);
    assert.equal(edit(field, "+\nmore"), "verified", expected);
    assert.equal(page.read(field), expected);
  }
});

test("Chrome's no-break spaces count as the spaces they stand for only where spaces collapse", () => {
  for (const [whiteSpace, result] of [["normal", "verified"], ["pre-wrap", "unconfirmed"]]) {
    const { page, edit } = fixture();
    const field = page.field("div", EDITABLE);
    field.style.whiteSpace = whiteSpace;
    const insert = page.execCommand;
    page.execCommand = (name, ui, text) => insert(name, ui, text.replaceAll("  ", "\u00A0 "));
    assert.equal(edit(field, "a  b"), result);
  }
});

test("a page that refuses, changes or loses the edit gets no second one", () => {
  const cases = {
    "refused text": [({ field }) => field.listen("beforeinput", event => event.preventDefault()), "unconfirmed", 0],
    "focus moved before the edit": [({ page, field, other }) => field.listen("beforeinput", () => { page.document.activeElement = other; }), "unconfirmed", 0],
    "another nonempty selection": [({ page, field }) => field.listen("beforeinput", () => {
      if (field.localName === "div") Object.assign(page.selection.getRangeAt(0), page.range(field.childNodes[0], 0, field.childNodes[0], 2));
      else field.setSelectionRange(0, 2);
    }), "unconfirmed", 0],
    "a removed field": [({ field }) => field.listen("beforeinput", () => field.remove()), "unconfirmed", 0],
    "a field that turned read-only": [({ field }) => field.listen("beforeinput", () => field.setAttribute(field.localName === "div" ? "inert" : "readonly", "")), "unconfirmed", 0],
    "a field that asks for a password now": [({ field }) => field.listen("beforeinput", () => field.setAttribute("autocomplete", "current-password")), "unconfirmed", 0],
    "a field with another meaning": [({ field }) => field.listen("beforeinput", () => field.setAttribute("aria-label", "Something else")), "unconfirmed", 0],
    "text the page wrote itself": [({ page, field }) => field.listen("beforeinput", event => {
      event.preventDefault();
      if (field.localName === "div") field.childNodes[0].data = "page"; else field.value = "page";
      page.wrote = true;
    }), "unconfirmed", 0],
    "focus moved by the edit": [({ page, field, other }) => field.listen("input", () => { page.document.activeElement = other; }), "unconfirmed", 1],
    "text the page changed after the edit": [({ field }) => field.listen("input", () => {
      if (field.localName === "div") field.childNodes[0].data = "OLD"; else field.value = "OLD";
    }), "unconfirmed", 1],
    "an edit without effect": [({ page }) => { page.execCommand = () => { page.commands++; return true; }; }, "unconfirmed", 1],
    "an edit that throws": [({ page }) => { page.execCommand = () => { page.commands++; throw new Error("no"); }; }, "unconfirmed", 1],
    "another field edited meanwhile": [({ observer, field, other }) => {
      let once = true;
      field.listen("input", () => {
        if (once) observer.event({ type: "input", inputType: "insertText", isTrusted: true, target: other, composedPath: () => [other] });
        once = false;
      });
    }, "unconfirmed", 1],
  };
  for (const [tag, attributes] of [["textarea", {}], ["div", EDITABLE]]) for (const [name, [arrange, result, commands]] of Object.entries(cases)) {
    const f = fixture();
    const other = f.page.field("textarea");
    const field = f.page.field(tag, attributes, tag === "div" ? ["old"] : []);
    if (tag !== "div") field.value = "old";
    arrange({ ...f, field, other });
    assert.equal(f.edit(field, "new\nline", true), result, `${tag}: ${name}`);
    assert.equal(f.page.commands, commands, `${tag}: ${name}`);
    assert.equal(other.value, "", `${tag}: ${name}`);
    // The page got the text once, and nothing but the page itself changed the field.
    assert.equal(f.page.offered.length, 1, `${tag}: ${name}`);
    if (!commands && !f.page.wrote) assert.equal(f.page.read(field), "old", `${tag}: ${name}`);
  }
});

test("a page that refuses the text and writes it later got it once", async () => {
  for (const [tag, attributes] of [["textarea", {}], ["div", EDITABLE]]) {
    const { page, observer, mark, edit } = fixture();
    const field = page.field(tag, attributes, tag === "div" ? ["old"] : []);
    if (tag !== "div") field.value = "old";
    const written = Promise.withResolvers();
    field.listen("beforeinput", event => {
      event.preventDefault();
      setTimeout(() => {
        if (tag === "div") field.childNodes[0].data = event.data; else field.value = event.data;
        written.resolve();
      });
    });
    const request = mark();
    assert.equal(edit(field, "new", true, request), "unconfirmed", tag);
    assert.equal(page.read(field), "old", "the field is still unchanged when the function answers");
    await written.promise;
    assert.equal(page.read(field), "new");
    assert.deepEqual([page.offered.length, page.commands], [1, 0]);
    assert.deepEqual(observer.send("sample").interactions, []);
  }
});

test("a page that redraws the same text during the offer isn't edited", () => {
  const { page, edit } = fixture();
  const field = page.field("div", EDITABLE, ["old"]);
  field.listen("beforeinput", () => { field.childNodes[0].remove(); field.insert(page.text("old")); });
  assert.equal(edit(field, "new"), "unconfirmed");
  assert.equal(page.commands, 0);
});

test("only the current unused mark of this document allows an edit, and only before any input", () => {
  const cases = {
    "another mark": (f, request) => { f.observer.send("mark", { mark: "later", documentId: "document", expectations: [], edit: true }); return request; },
    "a mark for keys": f => f.mark({ edit: undefined }),
    "a closed mark": (f, request) => { f.observer.send("close", { mark: "edit", documentId: "document" }); return request; },
    "an expired mark": (f, request) => { f.observer.advance(30000); return request; },
    "another document": (f, request) => ({ ...request, documentId: "other" }),
    "a later sequence": (f, request) => ({ ...request, sequence: request.sequence + 1 }),
    "the person's key": (f, request) => { f.observer.event({ type: "keydown", isTrusted: true, target: f.field }); return request; },
    "the person's key and its new sequence": (f, request) => { f.observer.event({ type: "keydown", isTrusted: true, target: f.field }); return { ...request, sequence: request.sequence + 1 }; },
    "a restored page": (f, request) => { f.observer.event({ type: "pageshow", isTrusted: true, persisted: true }); return request; },
    "an observer that ended": (f, request) => { f.observer.runtime.id = undefined; return request; },
    "no observer": (f, request) => { f.observer.marker = undefined; return request; },
    "no request": () => undefined,
  };
  for (const [name, arrange] of Object.entries(cases)) {
    const f = fixture();
    f.field = f.page.field("textarea");
    f.field.value = "old";
    f.field.setSelectionRange(1, 1);
    const request = arrange(f, f.mark()) ?? null;
    assert.equal(f.edit(f.field, "new", false, request), "stopped", name);
    assert.deepEqual([f.field.value, f.field.selection, f.page.offered.length, f.page.commands], ["old", [1, 1, "none"], 0, 0], name);
  }
  const f = fixture();
  const field = f.page.field("textarea");
  const request = f.mark();
  assert.equal(f.edit(field, "once", false, request), "verified");
  assert.equal(f.edit(field, "twice", false, request), "stopped");
  assert.equal(f.edit(field, "twice", false, { ...request, sequence: request.sequence + 1 }), "stopped");
  assert.equal(field.value, "once");
});

test("a mark that ends while the page has the text leaves the outcome open", () => {
  for (const end of [
    f => f.observer.send("close", { mark: "edit", documentId: "document" }),
    f => f.observer.event({ type: "keydown", isTrusted: true, target: f.field }),
    f => { f.observer.runtime.id = undefined; },
    // Still ready at the last check, but not when the edit begins.
    f => { const { run } = f.observer.marker.edit; f.observer.marker.edit.run = (...args) => { f.observer.send("close", { mark: "edit", documentId: "document" }); return run(...args); }; },
  ]) {
    const f = fixture();
    f.field = f.page.field("textarea");
    f.field.listen("beforeinput", () => end(f));
    assert.equal(f.edit(f.field, "text"), "unconfirmed", end.toString());
    assert.deepEqual([f.field.value, f.page.offered.length, f.page.commands], ["", 1, 0], end.toString());
  }
});

test("another input during the edit makes it unconfirmed and isn't attributed", () => {
  const { page, observer, edit, history } = fixture();
  const field = page.field("textarea");
  page.beforeCommand = () => observer.event({ type: "keydown", isTrusted: true, target: field });
  assert.equal(edit(field, "text"), "unconfirmed");
  assert.deepEqual(history().map(({ kind, agent }) => [kind, agent]), [["keydown", undefined], ["input", "edit"]]);
});

test("thousands of lines leave the person's earlier events in the history", () => {
  const { page, observer, edit, history } = fixture();
  const field = page.field("textarea");
  observer.event({ type: "keydown", isTrusted: true, target: field });
  assert.equal(edit(field, "\n".repeat(5000)), "verified");
  assert.deepEqual(history().map(({ sequence, kind, agent }) => [sequence, kind, agent]), [[1, "keydown", undefined], [2, "input", "edit"]]);
});

test("a field that needs keys is left alone, so that keys can follow", () => {
  const cases = [
    ...["email", "url", "tel", "number", "date"].map(type => ["input", { type }]),
    ["input", { type: "text" }, () => [], "two\nlines"],
    ["div", EDITABLE, page => [page.element("p", {}, [page.element("br")])]],
    ["div", EDITABLE, page => [page.element("b", {}, ["bold"])]],
    ["div", EDITABLE, page => [page.element("div", { class: "line" }, ["text"])]],
    ["div", EDITABLE, page => [page.element("div")]],
    ["div", EDITABLE, () => ["\n  text\n"]],
    ["div", EDITABLE, () => ["text "]],
    ...["ProseMirror", "ql-editor", "cm-editor", "monaco-editor"].map(name => ["div", { ...EDITABLE, class: name }]),
    ["div", { ...EDITABLE, "data-lexical-editor": "true" }],
  ];
  for (const [tag, attributes, children = () => [], text = "text"] of cases) {
    const { page, edit } = fixture();
    const field = page.field(tag, attributes, children(page));
    const before = page.read(field);
    assert.equal(edit(field, text, true), "unsupported", JSON.stringify([tag, attributes]));
    assert.deepEqual([page.read(field), page.selection.rangeCount, page.offered.length, page.commands], [before, 0, 0, 0]);
  }
  for (const arrange of [
    page => { const field = page.field("textarea"); field.size = { width: 1, height: 1 }; return field; },
    page => { const field = page.field("textarea"); field.style.opacity = "0"; return field; },
    page => page.field("div", {}, [], page.document.body.insert(page.element("div", EDITABLE))),
    page => { page.document.designMode = "on"; return page.field("div", EDITABLE); },
    page => { page.document.body.setAttribute("contenteditable", "true"); page.document.activeElement = page.document.body; return page.document.body; },
    page => { const root = page.shadow(page.field("x-field"), "closed"); root.activeElement = page.field("textarea", {}, [], root); return root.activeElement; },
  ]) {
    const { page, edit } = fixture();
    const field = arrange(page);
    assert.equal(edit(field, "text"), "unsupported", arrange.toString());
    assert.equal(page.offered.length, 0);
  }
});

const SENSITIVE = [{ type: "password" }, { type: "text", autocomplete: "one-time-code" }, { type: "text", autocomplete: "section-pay cc-number" }];

// A field after another control in one form, with the caret inside the old text.
function inForm(tag, attributes, neighbour) {
  const f = fixture();
  const form = f.page.document.body.insert(f.page.element("form"));
  if (neighbour) f.page.field("input", neighbour, [], form);
  const field = f.page.field(tag, attributes, tag === "div" ? ["old"] : [], form);
  if (tag === "div") f.page.selection.addRange(f.page.range(field.childNodes[0], 1));
  else { field.value = "old"; field.setSelectionRange(1, 2, "backward"); }
  const caret = () => tag === "div" ? [f.page.selection.anchorNode, f.page.selection.anchorOffset, f.page.selection.focusOffset] : field.selection;
  const before = caret();
  const untouched = name => {
    assert.deepEqual([f.page.read(field), f.page.offered.length, f.page.commands], ["old", 0, 0], name);
    assert.deepEqual(caret(), before, name);
    assert.deepEqual(f.history(), [], name);
  };
  return { ...f, form, field, untouched };
}

test("an ordinary field beside a sensitive control is left to the checks for keys", () => {
  for (const neighbour of SENSITIVE) for (const [tag, attributes] of [["input", { type: "text", name: "username" }], ["textarea", {}], ["div", EDITABLE]]) {
    for (const replace of [false, true]) {
      const name = JSON.stringify([tag, neighbour, replace]);
      const { field, edit, untouched } = inForm(tag, attributes, neighbour);
      assert.equal(edit(field, "text", replace), "unsupported", name);
      untouched(name);
    }
  }
  const other = inForm("textarea", {}, undefined);
  const elsewhere = other.page.document.body.insert(other.page.element("form"));
  other.page.field("input", SENSITIVE[0], [], elsewhere);
  other.page.document.activeElement = other.field;
  assert.equal(other.edit(other.field, "text"), "verified", "a control of another form says nothing about this field");
});

test("a protected field is a stop, never a reason to send keys, whatever stands beside it", () => {
  for (const neighbour of [undefined, ...SENSITIVE]) for (const [tag, attributes] of [
    ["input", { type: "password" }], ["textarea", { inert: "" }], ["textarea", { autocomplete: "billing cc-number" }],
    ["textarea", { name: "userPassword" }], ["div", { ...EDITABLE, id: "card_number" }], ["div", { contenteditable: "false" }],
    ["input", { type: "password", readonly: "" }], ["input", { type: "text", name: "otp", disabled: "", maxlength: "1" }],
    ["div", { ...EDITABLE, id: "card_number", class: "ProseMirror" }],
  ]) {
    const name = JSON.stringify([tag, attributes, neighbour]);
    const { field, edit, untouched } = inForm(tag, attributes, neighbour);
    assert.equal(edit(field, "text", true), "stopped", name);
    untouched(name);
  }
});

test("a disabled or read-only field says so, also when Chrome took its focus", () => {
  for (const neighbour of [undefined, SENSITIVE[0]]) for (const [tag, attributes] of [
    ["input", { type: "text", disabled: "" }], ["textarea", { disabled: "" }], ["textarea", { readonly: "" }], ["input", { type: "email", readonly: "", maxlength: "1" }],
  ]) for (const keepsFocus of [true, false]) {
    const name = JSON.stringify([tag, attributes, neighbour, keepsFocus]);
    const { page, field, edit, untouched } = inForm(tag, attributes, neighbour);
    if (!keepsFocus) page.document.activeElement = page.document.body;
    assert.equal(edit(field, "text", true), "not_writable", name);
    untouched(name);
  }
});

test("a sensitive control that appears while the page has the text ends the edit", () => {
  for (const [tag, attributes] of [["textarea", {}], ["div", EDITABLE]]) {
    const { page, form, field, edit } = inForm(tag, attributes, { type: "text" });
    field.listen("beforeinput", () => form.insert(page.element("input", SENSITIVE[0])));
    assert.equal(edit(field, "text", true), "unconfirmed");
    assert.deepEqual([page.read(field), page.offered.length, page.commands], ["old", 1, 0]);
  }
});

test("a text longer than the field allows leaves the old text whole", () => {
  for (const [text, replace] of [["123456", true], ["123", false], ["12👩", false]]) {
    const { field, edit, untouched } = inForm("textarea", { maxlength: "5" });
    assert.equal(edit(field, text, replace), "too_long", text);
    untouched(text);
  }
  const { field, edit } = inForm("textarea", { maxlength: "5" });
  assert.equal(edit(field, "12345", true), "verified");
});

test("a field in an open shadow root can be edited", () => {
  const { page, edit } = fixture();
  const root = page.shadow(page.field("x-field"), "open");
  const field = page.field("textarea", {}, [], root);
  root.activeElement = field;
  assert.equal(edit(field, "text"), "verified");
});

test("the edit refuses the same field words as cerebellum's classification", async () => {
  const rust = await readFile(new URL("../../crates/cerebellum-permissions/src/classification.rs", import.meta.url), "utf8");
  const quoted = text => [...text.matchAll(/"([^"]+)"/g)].map(([, word]) => word);
  const list = name => quoted(checkedEdit.toString().match(new RegExp(`const ${name} = \\[([\\s\\S]*?)\\];`))[1]);
  assert.deepEqual(list("autofill"), ["CREDENTIAL_TOKENS", "FINANCIAL_TOKENS"].flatMap(name => quoted(rust.match(new RegExp(`const ${name}: &\\[&str\\] = &\\[([\\s\\S]*?)\\];`))[1])));
  assert.deepEqual(list("names"), [
    ...quoted(rust.match(/token\.as_str\(\),\s*("password"[\s\S]*?)\)/)[1]),
    ...quoted(rust.match(/fn payment_name_token[\s\S]*?matches!\(\s*token,([\s\S]*?)\)/)[1]),
  ]);
});
