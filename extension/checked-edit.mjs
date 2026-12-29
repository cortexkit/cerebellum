// Enters `text` into the field `this`, once. Runs in this extension's isolated
// world, so it reads Chrome's own properties, not what page scripts put over them.
// It is one synchronous task: neither the person nor a page timer can act between
// its steps, only the page's own event handlers can. It answers with one word and
// never with field content:
// - "unsupported": not a field for this; nothing was touched, so keys may follow.
// - "too_long": the field's limit is shorter than the result; nothing was touched.
// - "not_writable": the field is disabled or read-only; nothing was touched.
// - "stopped": another check failed before the page got the text, as an event or in
//   the field.
// - "verified": the field holds exactly the expected text and still has the focus.
// - "unconfirmed": anything else once the page got the text, even if nothing was
//   written: the page may still write it later.
// edit-text.mjs sends the source of this function, so it can use nothing outside it.
export default function checkedEdit(text, replace, request) {
  let offered = false;
  try {
    const observer = globalThis.__ckAgentSentinel?.edit;
    const page = this.ownerDocument;
    const root = this.getRootNode();
    const same = (a, b) => a.length === b.length && a.every((value, index) => value === b[index]);
    const focused = () => this.isConnected && this.ownerDocument === page && this.getRootNode() === root
      && page.hasFocus() && root.activeElement === this;
    if (!(this instanceof HTMLElement) || page !== document || !this.isConnected || !observer?.ready(request)) return "stopped";

    // The same words that make cerebellum refuse a field (classification.rs), looked
    // up again because the page may have changed the field since.
    const autofill = ["current-password", "new-password", "one-time-code", "cc-name", "cc-given-name", "cc-additional-name",
      "cc-family-name", "cc-number", "cc-exp", "cc-exp-month", "cc-exp-year", "cc-csc", "cc-type"];
    const names = ["password", "passwd", "pwd", "secret", "token", "otp", "totp", "passcode",
      "card", "cc", "ccnum", "cardnumber", "cvv", "cvc", "csc", "iban"];
    // A form's own properties can be hidden behind controls of the same name.
    const attribute = (node, name) => Element.prototype.getAttribute.call(node, name);
    const sensitive = node => node instanceof HTMLInputElement && node.type === "password"
      || (attribute(node, "autocomplete") ?? "").toLowerCase().split(/\s+/).some(token => autofill.includes(token));
    const words = name => (name ?? "").replace(/([a-z])([A-Z])/g, "$1-$2").replace(/([A-Z])([A-Z][a-z])/g, "$1-$2")
      .toLowerCase().split(/[_.-]+/);
    const control = this instanceof HTMLInputElement || this instanceof HTMLTextAreaElement;
    const formOf = () => control ? this.form : this.closest("form");
    const formControls = form => form ? [...root.querySelectorAll("input,select,textarea,button")].filter(node => node.form === form) : [];
    const protectedField = () => sensitive(this) || !!this.closest("[inert]") || !control && !this.isContentEditable
      || [attribute(this, "name"), attribute(this, "id")].flatMap(words).some(word => names.includes(word));
    const writable = () => !this.matches(":disabled") && !(control && this.readOnly);
    const besideSensitive = () => formControls(formOf()).some(node => node !== this && sensitive(node));
    if (protectedField()) return "stopped";
    // Checked before the focus, because Chrome takes the focus from a disabled field.
    if (!writable()) return "not_writable";
    if (!focused()) return "stopped";

    // From here to the selection, "unsupported" is allowed: nothing has happened yet.
    // An ordinary field may stand beside a password or card field, for example a user
    // name. Whether it can be typed into is decided by the checks for keys.
    if (besideSensitive()) return "unsupported";
    for (let ancestor = root; ancestor instanceof ShadowRoot; ancestor = ancestor.host.getRootNode()) {
      // The observer can't see which element inside a closed root gets an event.
      if (ancestor.mode === "closed" || !control) return "unsupported";
    }
    // These keep the document elsewhere and take what is typed from key events or
    // from their own handling of beforeinput.
    const editors = ".CodeMirror,.cm-editor,.monaco-editor,.ace_editor,.ProseMirror,.ql-editor,.ck-editor__editable,.mce-content-body,"
      + ".public-DraftEditor-content,.DraftEditor-root,[data-slate-editor],[data-lexical-editor],trix-editor";
    for (let node = this; node; node = node.parentElement ?? node.getRootNode().host) {
      if (node.matches(editors)) return "unsupported";
    }
    const style = getComputedStyle(this);
    const { width, height } = this.getBoundingClientRect();
    if (width <= 2 || height <= 2 || style.visibility !== "visible" || style.opacity === "0") return "unsupported";
    if (this instanceof HTMLInputElement && (!["text", "search"].includes(this.type) || text.includes("\n"))) return "unsupported";
    if (!control && (this === page.body || this === page.documentElement || page.designMode === "on"
        || this.parentElement?.isContentEditable || !["true", "plaintext-only"].includes(this.contentEditable))) return "unsupported";

    const keepsSpaces = ["pre", "pre-wrap", "break-spaces"].includes(style.whiteSpace);
    const keepsBreaks = keepsSpaces || style.whiteSpace === "pre-line";
    // The lines of an editable region made only of text, line breaks and the
    // blocks Chrome makes for lines. Undefined if it holds anything else. As on
    // screen, the last break of a block ends its line and doesn't begin another.
    const linesOf = isBlock => {
      const lines = [];
      const read = parent => {
        let line;
        const end = () => { lines.push(line ?? ""); line = undefined; };
        for (const node of parent.childNodes) {
          if (node.nodeType === Node.TEXT_NODE) {
            for (const [index, part] of (keepsBreaks ? node.data.split("\n") : [node.data]).entries()) {
              if (index) end();
              if (part) line = (line ?? "") + part;
            }
          } else if (node.localName === "br") end();
          else if (node.nodeType === Node.ELEMENT_NODE && isBlock(node) && node.childNodes.length) {
            if (line !== undefined) end();
            if (!read(node)) return false;
          } else return false;
        }
        if (line !== undefined) end();
        return true;
      };
      return read(this) ? lines : undefined;
    };
    // Where spaces collapse, Chrome writes some of them as no-break spaces.
    const joined = lines => keepsSpaces ? lines.join("\n") : lines.join("\n").replaceAll("\u00A0", " ");
    const lineBlock = node => node.localName === "div" && !node.attributes.length;
    const before = control ? undefined : linesOf(lineBlock);
    if (!control) {
      if (!before || !["normal", "nowrap", "pre-line"].includes(style.whiteSpace) && !keepsSpaces) return "unsupported";
      // Spaces that aren't shown could end up in the text, or vanish from it.
      if (!keepsSpaces && before.some(line => /^ | $| {2}|[\t\n\r\f]/.test(line))) return "unsupported";
    }
    const old = control ? this.value : joined(before);
    const expected = control ? (replace ? "" : old) + text : joined([(replace ? "" : old) + text]);
    // Chrome would cut the text. The old text must not go for a part of the new.
    if (control && this.maxLength >= 0 && expected.length > this.maxLength) return "too_long";

    const watched = ["type", "name", "id", "autocomplete", "readonly", "disabled", "inert", "maxlength", "contenteditable", "role",
      "placeholder", "title", "aria-label", "aria-labelledby", "aria-readonly", "aria-disabled", "inputmode", "form"];
    const facts = () => {
      const form = formOf();
      return [form, ...watched.map(name => attribute(this, name)),
        ...form ? ["action", "method", "name", "id"].map(name => attribute(form, name)) : [],
        ...formControls(form).flatMap(node => [node, node.type, ...["autocomplete", "name", "id"].map(name => attribute(node, name))])];
    };
    const content = () => {
      if (control) return [this.value];
      const nodes = [];
      const walk = node => { for (const child of node.childNodes) { nodes.push(child, child.data); walk(child); } };
      walk(this);
      return nodes;
    };
    const selection = () => {
      if (control) return [this.selectionStart, this.selectionEnd, this.selectionDirection];
      const { rangeCount, anchorNode, anchorOffset, focusNode, focusOffset } = page.getSelection();
      if (rangeCount !== 1) return [];
      const { startContainer, startOffset, endContainer, endOffset } = page.getSelection().getRangeAt(0);
      return [startContainer, startOffset, endContainer, endOffset, anchorNode, anchorOffset, focusNode, focusOffset];
    };
    const initial = { facts: facts(), content: content() };

    // Select within the field only: all of the old text to replace it, otherwise the
    // end of the last line, before the break or newline that only holds it open.
    const selects = replace && old !== "";
    if (control) this.setSelectionRange(selects ? 0 : old.length, old.length);
    else {
      const range = page.createRange();
      if (selects) range.selectNodeContents(this);
      else {
        let parent = this, last;
        const lastOf = node => [...node.childNodes].filter(child => child.nodeType !== Node.TEXT_NODE || child.data).at(-1);
        while ((last = lastOf(parent))?.localName === "div") parent = last;
        if (last?.nodeType === Node.TEXT_NODE) range.setStart(last, last.data.length - (keepsBreaks && last.data.endsWith("\n") ? 1 : 0));
        else range.setStart(parent, last ? [...parent.childNodes].indexOf(last) : 0);
        range.collapse(true);
      }
      page.getSelection().removeAllRanges();
      page.getSelection().addRange(range);
    }
    initial.selection = selection();
    const [start, startOffset, end, endOffset] = initial.selection;
    if (control ? start !== (selects ? 0 : old.length) || startOffset !== old.length
      : !this.contains(start) || !this.contains(end) || (start === end && startOffset === endOffset) === selects) return "stopped";
    const unchanged = () => observer.ready(request) && focused() && !protectedField() && writable() && !besideSensitive()
      && same(facts(), initial.facts) && same(content(), initial.content) && same(selection(), initial.selection);
    if (!unchanged()) return "stopped";

    // execCommand sends no beforeinput, so offer the text to the page this way. From
    // here on the page has the text. A page that cancels the event may write the text
    // by itself in a later task, so an unchanged field proves nothing any more.
    offered = true;
    const accepted = this.dispatchEvent(new InputEvent("beforeinput",
      { data: text, inputType: "insertText", bubbles: true, cancelable: true, composed: true }));
    if (!accepted || !unchanged()) return "unconfirmed";

    // Chrome's own editing command, so that the person can undo it.
    const clean = observer.run(request, this, () => { page.execCommand("insertText", false, text); });
    if (clean === undefined) return "unconfirmed";
    const after = control ? this.value : linesOf(node => ["div", "p"].includes(node.localName));
    return clean && focused() && after !== undefined && (control ? after : joined(after)) === expected ? "verified" : "unconfirmed";
  } catch {
    return offered ? "unconfirmed" : "stopped";
  }
}
