export default function typeClearState(mode = "read") {
  const focused = () => this.isConnected && this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this;
  if (!focused()) return null;
  const control = this instanceof HTMLInputElement || this instanceof HTMLTextAreaElement;
  if (!control && !this.isContentEditable) return null;

  const editors = [
    [".CodeMirror", ".CodeMirror-code", ".CodeMirror-line, .CodeMirror-line-like", ".CodeMirror-sizer"],
    [".cm-editor", ".cm-content", ".cm-line"],
    [".monaco-editor", ".view-lines", ".view-line", ".view-lines"],
    [".ace_editor", ".ace_text-layer", ".ace_line", ".ace_scrollbar-v > .ace_scrollbar-inner"],
  ];
  const visible = element => {
    const style = getComputedStyle(element);
    const rect = element.getBoundingClientRect();
    return rect.width > 2 && rect.height > 2 && style.visibility === "visible" && style.opacity !== "0";
  };
  const embedded = "img,svg,canvas,video,audio,object,embed,iframe,input,textarea,hr";
  const codeTextEmpty = element => element.textContent.length === 0 && !element.querySelector(embedded)
    && element.querySelectorAll("br").length <= 1 && /^[\r\n]?$/.test(element.innerText);
  const richTextEmpty = element => {
    const marker = "[data-slate-placeholder]";
    const placeholders = [...element.querySelectorAll(marker)].filter(node => !node.parentElement.closest(marker));
    const stripMarkers = text => text.replace(/[\u200B\uFEFF\u2060]/g, "");
    const readText = property => {
      let text = stripMarkers(element[property]);
      // Subtract only the text of actual placeholder nodes, once per node.
      // Preserve innerText's rendered line breaks outside those subtrees.
      for (const placeholder of placeholders) text = text.replace(stripMarkers(placeholder[property]), "");
      return text;
    };
    const content = selector => [...element.querySelectorAll(selector)].filter(node => !node.closest(marker));
    return readText("textContent") === "" && /^[\r\n]?$/.test(readText("innerText"))
      && !content(`${embedded},[contenteditable="false"]`).length && content("br").length <= 1;
  };
  const controlEmpty = control && this.value === "" && !this.validity.badInput;
  const modifiers = navigator.platform.startsWith("Mac") ? 4 : 2;

  // An editor can leave its input mirror blank while its document still has
  // text. Require a rendered line as well: a missing or unpainted viewport
  // provides no evidence that the document was cleared.
  for (let node = this; node; node = node.parentElement ?? node.getRootNode().host) {
    for (const [editor, area, line, extent] of editors) {
      if (!node.matches(editor)) continue;
      const rendered = node.querySelector(area);
      const lines = rendered?.querySelectorAll(line);
      // Some editors render just the visible rows even if the rest of the
      // document is very large. Only accept a one-line document extent, or
      // CodeMirror 6's one DOM line with no virtual gap or folded range.
      const height = extent && node.querySelector(extent)?.getBoundingClientRect().height;
      const lineHeight = lines?.length === 1 ? lines[0].getBoundingClientRect().height : 0;
      return { kind: editor, modifiers, empty: (control ? controlEmpty : codeTextEmpty(this)) && !!rendered && visible(rendered)
        && (!extent || height >= lineHeight && height < 2 * lineHeight)
        && !rendered.querySelector(".cm-gap, .cm-foldPlaceholder, .CodeMirror-foldmarker, .ace_fold, .folded-background")
        && lines.length === 1 && visible(lines[0]) && codeTextEmpty(rendered) };
    }
  }
  if (!visible(this)) return { kind: "mirror", modifiers, empty: false };
  const empty = control ? controlEmpty : richTextEmpty(this);
  const selected = mode === "prepare" || mode === "replace" && control && !empty;
  if (selected) {
    // Keep an ordinary field's selection scoped to the field, including
    // when an editable region is empty or already selected.
    if (control) this.select();
    else {
      const range = this.ownerDocument.createRange();
      range.selectNodeContents(this);
      const selection = this.ownerDocument.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
  }
  return focused() ? { kind: control ? "field" : "editable", modifiers: 0, empty, selected } : null;
}
