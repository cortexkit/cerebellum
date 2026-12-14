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
  if (this.ownerDocument.getAnimations().some(animation => animation.pending || animation.playState === 'running')) return null;
  let node = this;
  for (let depth = 0; node; depth++) {
    if (depth === 256) return null;
    const s = getComputedStyle(node);
    if (s.transform !== 'none' || s.translate !== 'none' || s.rotate !== 'none' || s.scale !== 'none'
        || s.perspective !== 'none' || s.offsetPath !== 'none' || s.filter !== 'none'
        || s.backdropFilter !== 'none' || s.zoom !== '1'
        || !['', 'none'].includes(s.getPropertyValue('-webkit-box-reflect'))) return null;
    const parent = node.parentNode;
    node = node.assignedSlot || node.parentElement || parent?.host;
  }
  const {left, top, right, bottom} = this.getBoundingClientRect();
  const s = getComputedStyle(this);
  return [left, top, right, bottom,
    left + parseFloat(s.borderLeftWidth) + parseFloat(s.paddingLeft),
    top + parseFloat(s.borderTopWidth) + parseFloat(s.paddingTop)];
}`;

export async function screenshotFrameRects(frames, expected) {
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
        const parentBox = parent.parent_id ? await box(parent) : [0, 0, 0, 0, 0, 0];
        const backendNodeId = ownerIds.get(frame.frame_id);
        const { model } = await geometry.send(parent, "DOM.getBoxModel", { backendNodeId });
        // Chrome may return an axis-aligned bounding rect for a rotated owner.
        // Check the actual border quad as well, even across a shadow boundary.
        const q = model?.border;
        if (!Array.isArray(q) || q.length !== 8 || !q.every(Number.isFinite)
            || q[0] !== q[6] || q[2] !== q[4] || q[1] !== q[3] || q[5] !== q[7] || q[0] >= q[2] || q[1] >= q[7]) throw unavailable();
        const world = await geometry.world(parent);
        const object = await geometry.object(parent, world, backendNodeId);
        const result = await geometry.send(parent, "Runtime.callFunctionOn", {
          objectId: object, functionDeclaration: READ_BOX, returnByValue: true,
        });
        const rect = result.result?.value;
        if (result.exceptionDetails || !Array.isArray(rect) || rect.length !== 6 || !rect.every(Number.isFinite)
            || rect[0] >= rect[2] || rect[1] >= rect[3]) throw unavailable();
        boxes.set(frame.frame_id, rect.map((edge, index) => edge + parentBox[4 + index % 2]));
      }
      return boxes.get(frame.frame_id);
    }
    const rects = [];
    for (const id of hidden) rects.push((await box(byId.get(id))).slice(0, 4));
    // The Rust bracket compares this counter as well as coordinates. A DOM
    // mutation can move an owner back to the same position before the reread.
    return { rects, mappings, layout_revision: frames.layoutRevision };
  } catch (error) {
    await frames.guard();
    if (error instanceof Refusal && error.reason === "screenshot_not_ready") throw error;
    throw unavailable();
  }
}
