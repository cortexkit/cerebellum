import { FrameGeometry } from "./frame-geometry.mjs";
import { Refusal } from "./errors.mjs";

const GEOMETRY_REMEDY = "Chrome could not verify the bounds of hidden embedded content. Read a text snapshot instead.";
const unavailable = () => new Refusal("screenshot_not_ready", GEOMETRY_REMEDY);
const ownerNames = new Set(["iframe", "frame", "fencedframe", "portal", "object", "embed"]);

// The isolated world supplies browser getters instead of page wrappers. The
// rectangle is local to this parent document, even in a shared CDP session.
const READ_BOX = `function() {
  if (!this.isConnected || !['iframe', 'frame'].includes(this.localName) || this.getClientRects().length !== 1) return null;
  const viewport = this.ownerDocument.defaultView.visualViewport;
  if (viewport?.scale !== 1 || viewport.offsetTop !== 0 || viewport.offsetLeft !== 0) return null;
  let node = this;
  let transformed = false;
  for (let depth = 0; node; depth++) {
    if (depth === 256) return null;
    const s = getComputedStyle(node);
    transformed ||= s.transform !== 'none' || s.translate !== 'none' || s.rotate !== 'none'
      || s.scale !== 'none' || s.perspective !== 'none' || s.offsetPath !== 'none';
    if (s.filter !== 'none' || s.backdropFilter !== 'none' || s.zoom !== '1'
        || !['', 'none'].includes(s.getPropertyValue('-webkit-box-reflect'))) return null;
    const parent = node.parentNode;
    node = node.assignedSlot || node.parentElement || parent?.host;
  }
  const {left, top, right, bottom} = this.getBoundingClientRect();
  const s = getComputedStyle(this);
  return [left, top, right, bottom,
    left + parseFloat(s.borderLeftWidth) + parseFloat(s.paddingLeft),
    top + parseFloat(s.borderTopWidth) + parseFloat(s.paddingTop), transformed];
}`;

const PAGE_STILL = `!document.documentElement?.matches(':active-view-transition')
  && !document.getAnimations().some(animation => animation.pending
    || animation.playState === 'running' || animation.playState === 'paused')`;

// Watch only the document that owns this element, never the document inside
// the frame. Background tabs can pause animation frames, so neither geometry
// read waits for a tick. The watch cannot observe the exact composited frame.
const WATCH_BOX = `function(token, before) {
  const measure = () => (${READ_BOX}).call(this);
  const still = () => (${PAGE_STILL});
  const watches = globalThis.cortexkitScreenshotWatches ??= new WeakMap();
  const box = measure();
  if (before) {
    watches.get(this)?.stop();
    const watch = { token, until: performance.now() + 2000, changed: !box || !still() };
    const mutations = new MutationObserver(() => { watch.changed = true; });
    mutations.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    let raf, timeout;
    watch.stop = () => { mutations.disconnect(); cancelAnimationFrame(raf); clearTimeout(timeout); };
    watch.hasPendingMutation = () => mutations.takeRecords().length !== 0;
    watches.set(this, watch);
    const tick = () => {
      const current = measure();
      watch.changed ||= !current || !still() || current.some((value, i) => value !== box[i]);
      if (!watch.changed) raf = requestAnimationFrame(tick);
    };
    if (!watch.changed) raf = requestAnimationFrame(tick);
    timeout = setTimeout(watch.stop, 2000);
    return [box, watch.changed];
  }
  const watch = watches.get(this);
  if (watch?.token !== token) return [box, true];
  const changed = watch.changed || watch.hasPendingMutation() || performance.now() >= watch.until || !box || !still();
  watch.stop();
  watches.delete(this);
  return [box, changed];
}`;

export async function screenshotFrameRects(frames, expected) {
  const before = !frames.screenshotWatch;
  try {
    const { mappings, complete } = await frames.read();
    const jobs = new Map(expected.frames);
    const hidden = new Set(expected.hidden);
    if (!complete || jobs.size !== expected.frames.length || jobs.size !== mappings.length || hidden.size !== expected.hidden.length
        || mappings.some(frame => jobs.get(frame.frame_id) !== frame.loader_id)
        || [...hidden].some(id => !mappings.some(frame => frame.frame_id === id && frame.parent_id))) throw unavailable();

    const geometry = new FrameGeometry(frames, mappings);
    const byId = new Map(mappings.map(frame => [frame.frame_id, frame]));
    const ownerIds = new Map();
    for (const child of mappings) {
      if (!child.parent_id) continue;
      const parent = byId.get(child.parent_id);
      if (!parent) throw unavailable();
      const owner = await geometry.owner(parent, child);
      if (!Number.isSafeInteger(owner) || owner <= 0) throw unavailable();
      ownerIds.set(child.frame_id, owner);
    }
    // Neither target discovery nor webNavigation is proof that every layout
    // owner was mapped (for example a fenced frame may have neither entry).
    const sessions = new Map(mappings.map(frame => [frame.session_id, frame]));
    if (hidden.size && before) frames.screenshotWatch = crypto.randomUUID();
    for (const [session, frame] of sessions) {
      const known = new Set(mappings.filter(child => byId.get(child.parent_id)?.session_id === session).map(child => ownerIds.get(child.frame_id)));
      await geometry.send(frame, "DOM.enable", {});
      const { nodes } = await geometry.send(frame, "DOM.getFlattenedDocument", { depth: -1, pierce: true });
      if (!Array.isArray(nodes) || nodes.some(node => ownerNames.has(node.localName) && !known.has(node.backendNodeId))) throw unavailable();
    }

    const boxes = new Map();
    let wholeViewport;
    async function viewportBox(root) {
      if (!wholeViewport) {
        const { cssVisualViewport: viewport } = await geometry.send(root, "Page.getLayoutMetrics", {});
        const width = viewport?.clientWidth, height = viewport?.clientHeight;
        if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) throw unavailable();
        wholeViewport = [0, 0, width, height, 0, 0, true];
      }
      return wholeViewport;
    }
    async function box(frame) {
      if (!boxes.has(frame.frame_id)) {
        const parent = byId.get(frame.parent_id);
        const parentBox = parent.parent_id ? await box(parent) : [0, 0, 0, 0, 0, 0, false];
        if (parentBox[6]) return parentBox;
        const backendNodeId = ownerIds.get(frame.frame_id);
        const world = await geometry.world(parent);
        const object = await geometry.object(parent, world, backendNodeId);
        const result = await geometry.send(parent, "Runtime.callFunctionOn", {
          objectId: object, functionDeclaration: WATCH_BOX, returnByValue: true,
          arguments: [{ value: frames.screenshotWatch }, { value: before }],
        });
        const value = result.result?.value;
        if (result.exceptionDetails || !Array.isArray(value) || value.length !== 2 || typeof value[1] !== "boolean") throw unavailable();
        const [rect, moving] = value;
        const valid = Array.isArray(rect) && rect.length === 7 && rect.slice(0, 6).every(Number.isFinite)
          && typeof rect[6] === "boolean" && rect[0] < rect[2] && rect[1] < rect[3];
        // A moving owner can leave both samples. Its contents cannot escape
        // the containing document's frame; if that is the top document, use
        // the entire viewport. A transformed ancestor also covers its subtree.
        boxes.set(frame.frame_id, moving || !valid
          ? parent.parent_id ? [...parentBox.slice(0, 6), true] : await viewportBox(parent)
          : [...rect.slice(0, 6).map((edge, index) => edge + parentBox[4 + index % 2]), rect[6]]);
      }
      return boxes.get(frame.frame_id);
    }
    const rects = [];
    for (const id of hidden) rects.push((await box(byId.get(id))).slice(0, 4));
    return { rects, mappings };
  } catch (error) {
    frames.screenshotWatch = undefined;
    await frames.guard();
    if (error instanceof Refusal && error.reason === "screenshot_not_ready") throw error;
    throw unavailable();
  } finally {
    if (!before) frames.screenshotWatch = undefined;
  }
}
