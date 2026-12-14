import { FrameGeometry } from "./frame-geometry.mjs";
import { bounded, Refusal } from "./errors.mjs";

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

// Sample compositor-driven geometry across the capture without freezing the
// page. This is not a compositor fence: a page can move an owner in sync with
// capture and between samples. The watch expires even if the plan detaches.
const WATCH_BOX = `async function(token, before) {
  const measure = () => (${READ_BOX}).call(this);
  const watches = globalThis.cortexkitScreenshotWatches ??= new WeakMap();
  if (before) {
    const box = measure();
    if (!box) return null;
    const watch = { token, box, changed: false };
    watches.set(this, watch);
    const tick = () => {
      if (watches.get(this) !== watch || performance.now() >= watch.until) return;
      const current = measure();
      if (!current || current.some((value, i) => value !== box[i])) watch.changed = true;
      else requestAnimationFrame(tick);
    };
    watch.until = performance.now() + 2000;
    requestAnimationFrame(tick);
  }
  const watch = watches.get(this);
  if (watch?.token !== token) return null;
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  if (!before) watches.delete(this);
  return watch.changed || performance.now() >= watch.until ? null : measure();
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
    if (hidden.size && before) {
      frames.screenshotWatch = { token: crypto.randomUUID(), animation: frames.animationRevision };
      await Promise.all([...sessions.values()].map(frame => geometry.send(frame, "Animation.enable", {})));
    }
    if (hidden.size) await Promise.all(mappings.map(async frame => {
      const response = await geometry.send(frame, "Runtime.evaluate", {
        contextId: await geometry.world(frame), expression: PAGE_STILL, returnByValue: true,
      });
      if (response.exceptionDetails || response.result?.value !== true) throw unavailable();
    }));
    for (const [session, frame] of sessions) {
      const known = new Set(mappings.filter(child => byId.get(child.parent_id)?.session_id === session).map(child => ownerIds.get(child.frame_id)));
      await geometry.send(frame, "DOM.enable", {});
      const { nodes } = await geometry.send(frame, "DOM.getFlattenedDocument", { depth: -1, pierce: true });
      if (!Array.isArray(nodes) || nodes.some(node => ownerNames.has(node.localName) && !known.has(node.backendNodeId))) throw unavailable();
    }

    const boxes = new Map();
    async function box(frame) {
      if (!boxes.has(frame.frame_id)) {
        const parent = byId.get(frame.parent_id);
        const parentBox = parent.parent_id ? await box(parent) : [0, 0, 0, 0, 0, 0, false];
        const backendNodeId = ownerIds.get(frame.frame_id);
        const { model } = await geometry.send(parent, "DOM.getBoxModel", { backendNodeId });
        const q = model?.border;
        if (!Array.isArray(q) || q.length !== 8 || !q.every(Number.isFinite)) throw unavailable();
        const world = await geometry.world(parent);
        const object = await geometry.object(parent, world, backendNodeId);
        const result = await bounded(geometry.send(parent, "Runtime.callFunctionOn", {
          objectId: object, functionDeclaration: WATCH_BOX, returnByValue: true, awaitPromise: true,
          arguments: [{ value: frames.screenshotWatch.token }, { value: before }],
        }), "reply", 600);
        const rect = result.result?.value;
        if (result.exceptionDetails || !Array.isArray(rect) || rect.length !== 7
            || !rect.slice(0, 6).every(Number.isFinite) || typeof rect[6] !== "boolean"
            || rect[0] >= rect[2] || rect[1] >= rect[3]) throw unavailable();
        // When an ancestor frame is transformed, a local offset cannot map its
        // descendants. Paint that ancestor's entire transformed border box.
        boxes.set(frame.frame_id, parentBox[6] ? parentBox : [
          ...rect.slice(0, 6).map((edge, index) => edge + parentBox[4 + index % 2]), rect[6],
        ]);
      }
      return boxes.get(frame.frame_id);
    }
    const rects = [];
    for (const id of hidden) rects.push((await box(byId.get(id))).slice(0, 4));
    if (hidden.size && frames.animationRevision !== frames.screenshotWatch.animation) throw unavailable();
    // Both geometry reads must see the same mutation count and frame map. A DOM
    // mutation can move an owner back to the same position before the reread.
    return { rects, mappings, layout_revision: frames.layoutRevision };
  } catch (error) {
    frames.screenshotWatch = undefined;
    await frames.guard();
    if (error instanceof Refusal && error.reason === "screenshot_not_ready") throw error;
    throw unavailable();
  } finally {
    if (!before) frames.screenshotWatch = undefined;
  }
}
