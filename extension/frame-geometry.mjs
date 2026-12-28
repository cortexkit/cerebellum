import { Refusal } from "./errors.mjs";
import { cssInputPoint } from "./input-frame.mjs";
import { PRESS_GUARD } from "./runtime-functions.mjs";

// This declaration is internal, never caller supplied. Use an isolated world so
// page scripts cannot replace computed-style getters used for frame dimensions.
const DIMENSIONS = "function(){const s=getComputedStyle(this);let w=parseFloat(s.width),h=parseFloat(s.height);if(s.boxSizing==='border-box'){w-=parseFloat(s.borderLeftWidth)+parseFloat(s.borderRightWidth)+parseFloat(s.paddingLeft)+parseFloat(s.paddingRight);h-=parseFloat(s.borderTopWidth)+parseFloat(s.borderBottomWidth)+parseFloat(s.paddingTop)+parseFloat(s.paddingBottom);}return {width:w,height:h};}";
// DOM.getNodeForLocation takes integer document coordinates. An isolated DOM
// hit takes the same fractional viewport coordinates as the mouse command.
export const ELEMENT_AT = `function(x, y) {
  let node = document.elementFromPoint(x, y);
  for (let depth = 0; node?.shadowRoot && depth < 64; depth++) {
    const root = node.shadowRoot;
    const inner = root.elementFromPoint(x, y);
    if (inner && inner !== node) {
      node = inner;
      continue;
    }
    // For text that a component shows, both name the component. A press goes to
    // the slot that shows it, which often stands in a button of the component.
    if (root.elementsFromPoint(x, y)[0] === node) break;
    const text = [...node.childNodes].find(child => child.nodeType === 3 && child.assignedSlot);
    return text?.assignedSlot ?? node;
  }
  return node;
}`;

const MATCHES_AT = `function(x, y, ...ancestors) {
  if (!this.isConnected || (${ELEMENT_AT})(x, y) !== this) return false;
  let node = this;
  for (const ancestor of ancestors) {
    if (node.assignedSlot || node.parentNode !== ancestor) return false;
    node = ancestor;
  }
  return true;
}`;

export function transformPoint(point, geometry, inverse = false) {
  const { quad: q, width, height } = geometry;
  if (!Array.isArray(q) || q.length !== 8 || ![...q, width, height, point.x, point.y].every(Number.isFinite) || width <= 0 || height <= 0
    || Math.abs(q[4] - (q[2] + q[6] - q[0])) > 0.05 || Math.abs(q[5] - (q[3] + q[7] - q[1])) > 0.05) throw new Refusal("frame_geometry_unavailable");
  const [ux, uy, vx, vy] = [q[2] - q[0], q[3] - q[1], q[6] - q[0], q[7] - q[1]];
  const determinant = ux * vy - uy * vx;
  if (Math.abs(determinant) < 1e-9) throw new Refusal("frame_geometry_unavailable");
  const u = inverse ? ((point.x - q[0]) * vy - (point.y - q[1]) * vx) / determinant : point.x / width;
  const v = inverse ? (ux * (point.y - q[1]) - uy * (point.x - q[0])) / determinant : point.y / height;
  if (u < 0 || u > 1 || v < 0 || v > 1) throw new Refusal("point_outside_frame");
  return inverse ? { x: u * width, y: v * height } : { x: q[0] + ux * u + vx * v, y: q[1] + uy * u + vy * v };
}

export class FrameGeometry {
  constructor(frames, mappings) { this.frames = frames; this.mappings = mappings; }
  target(frame) { return frame.session_id === "root" ? { tabId: this.frames.state.tabId } : this.frames.sessions.get(frame.session_id); }
  send(frame, method, params) { return this.frames.send(this.target(frame), method, params); }
  parent(frame) { return this.mappings.find(candidate => candidate.frame_id === frame.parent_id); }

  async owner(parent, child) {
    return (await this.send(parent, "DOM.getFrameOwner", { frameId: child.frame_id })).backendNodeId;
  }

  async world(frame) {
    const { executionContextId } = await this.send(frame, "Page.createIsolatedWorld", { frameId: frame.frame_id, worldName: "cortexkit-frame-geometry" });
    if (!Number.isSafeInteger(executionContextId) || executionContextId <= 0) throw new Refusal("frame_geometry_unavailable");
    return executionContextId;
  }

  async object(frame, context, backendNodeId) {
    const { object } = await this.send(frame, "DOM.resolveNode", { backendNodeId, ...(context === undefined ? {} : { executionContextId: context }) });
    if (!object?.objectId) throw new Refusal("element_intercepted");
    return object.objectId;
  }

  async geometry(parent, backendNodeId) {
    if (!Number.isSafeInteger(backendNodeId)) throw new Refusal("frame_geometry_unavailable");
    const box = await this.send(parent, "DOM.getBoxModel", { backendNodeId });
    const world = await this.send(parent, "Page.createIsolatedWorld", { frameId: parent.frame_id, worldName: "cortexkit-frame-geometry" });
    const object = await this.send(parent, "DOM.resolveNode", { backendNodeId, executionContextId: world.executionContextId });
    if (!object.object?.objectId || !Number.isSafeInteger(world.executionContextId)) throw new Refusal("frame_geometry_unavailable");
    const dimensions = await this.send(parent, "Runtime.callFunctionOn", { objectId: object.object.objectId, functionDeclaration: DIMENSIONS, returnByValue: true });
    // Remote objects die with this action's attachment; no object id crosses a plan.
    return { quad: box.model?.content, width: dimensions.result?.value?.width, height: dimensions.result?.value?.height };
  }

  async globalPoint(frame, point) {
    let seen = 0;
    while (frame.parent_id) {
      if (++seen > 64) throw new Refusal("frame_limit");
      const parent = this.parent(frame);
      if (!parent) throw new Refusal("frame_stale");
      if (parent.session_id !== frame.session_id) point = transformPoint(point, await this.geometry(parent, await this.owner(parent, frame)));
      frame = parent;
    }
    return point;
  }

  async observerPoint(scope, params) {
    const frame = this.mappings.find(candidate => candidate.frame_id === scope.frame_id);
    if (!frame || frame.loader_id !== scope.loader_id || frame.session_id !== scope.session_id) return null;
    let root = frame;
    let translated = null;
    for (let count = 0; root.parent_id; count++) {
      const parent = this.parent(root);
      if (count === 64 || !parent || root.unreadable_reason || parent.unreadable_reason) return null;
      const { quad: q, width, height } = await this.geometry(parent, await this.owner(parent, root));
      // The debugger reports owner quads in the parent session's CSS viewport.
      // A translated content box gives Blink's client origin without guessing
      // how the renderer rounds scaling, rotation, or perspective in routing.
      if (!Array.isArray(q) || q.length !== 8 || ![...q, width, height].every(Number.isFinite) || width <= 0 || height <= 0
          || q[2] - q[0] !== width || q[4] !== q[2] || q[6] !== q[0] || q[7] - q[1] !== height || q[3] !== q[1] || q[5] !== q[7]) return null;
      if (root === frame && parent.session_id === frame.session_id) translated = { x: q[0], y: q[1], width, height };
      root = parent;
    }
    const point = cssInputPoint(await this.send(frame, "Page.getLayoutMetrics", {}), params);
    // When the child uses a different debugger session, CDP starts in that
    // session's coordinates. Only a child in the same session needs an offset.
    if (!point || !translated) return point;
    const x = point.x - translated.x, y = point.y - translated.y;
    return x >= 0 && x < translated.width && y >= 0 && y < translated.height ? { x, y } : null;
  }

  async hit(point, scope, expected) {
    const scopedPoint = point;
    const root = this.mappings.find(frame => !frame.parent_id);
    if (!root) throw new Refusal("frame_stale");
    if (scope) {
      const current = this.mappings.find(frame => frame.frame_id === scope.frame_id);
      if (current?.unreadable_reason) throw new Refusal(`frame_${current.unreadable_reason}`);
      if (!current || current.loader_id !== scope.loader_id || current.session_id !== scope.session_id) throw new Refusal("frame_stale");
    }
    if (scope) point = await this.globalPoint(scope, point);
    const viewport = (await this.send(root, "Page.getLayoutMetrics", {})).cssVisualViewport;
    if (!viewport || ![viewport.offsetX, viewport.offsetY, viewport.clientWidth, viewport.clientHeight].every(Number.isFinite) || point.x < viewport.offsetX || point.y < viewport.offsetY || point.x >= viewport.offsetX + viewport.clientWidth || point.y >= viewport.offsetY + viewport.clientHeight) throw new Refusal("point_outside_viewport");
    let frame = root;
    let localPoint = point;
    for (let depth = 0; depth < 64; depth++) {
      if (frame.unreadable_reason) throw new Refusal(`frame_${frame.unreadable_reason}`);
      const contextId = await this.world(frame);
      if (expected && frame.frame_id === scope.frame_id) {
        const objectId = await this.object(frame, contextId, expected.backendNodeId);
        const { node } = await this.send(frame, "DOM.describeNode", { objectId, depth: 0 });
        if (node?.backendNodeId !== expected.backendNodeId || node.shadowRoots?.some(root => root.shadowRootType === "closed")) throw new Refusal("element_intercepted");
        const ancestors = [];
        for (const backend of expected.rowAncestors ?? []) ancestors.push(await this.object(frame, contextId, backend));
        // A registered listener below the row is a separate action the DOM
        // classifier cannot admit as passive. A delegated handler at or above
        // the row can still branch on the hit child; script intent is no more
        // observable there than on a directly hit element with a handler.
        for (const backend of ancestors.length ? [expected.backendNodeId, ...expected.rowAncestors.slice(0, -1)] : []) {
          // Inspect the page's main-world wrapper, but run no page-world code.
          const node = await this.object(frame, undefined, backend);
          const { listeners } = await this.send(frame, "DOMDebugger.getEventListeners", { objectId: node, depth: 1, pierce: false });
          if (!Array.isArray(listeners) || listeners.length) throw new Refusal("element_intercepted");
        }
        const check = await this.send(frame, "Runtime.callFunctionOn", {
          objectId, functionDeclaration: MATCHES_AT, returnByValue: true,
          arguments: [{ value: localPoint.x }, { value: localPoint.y }, ...ancestors.map(objectId => ({ objectId }))],
        });
        if (check.exceptionDetails || check.result?.value !== true) throw new Refusal("element_intercepted");
        const approved = expected.approvedBackendNodeId;
        if (approved !== undefined) {
          const anchor = approved === expected.backendNodeId ? objectId
            : ancestors[expected.rowAncestors.indexOf(approved)] ?? await this.object(frame, contextId, approved);
          const params = { objectId: anchor, functionDeclaration: PRESS_GUARD, returnByValue: true };
          const guarded = await this.send(frame, "Runtime.callFunctionOn", {
            ...params,
            arguments: [{ value: "arm" }, { value: localPoint.x }, { value: localPoint.y }, anchor === objectId ? { value: null } : { objectId }, { objectId }],
          });
          if (guarded.exceptionDetails || guarded.result?.value !== true) throw new Refusal("element_intercepted");
          return { ...params, arguments: [{ value: "read" }] };
        }
        return;
      }
      const result = await this.send(frame, "Runtime.evaluate", { contextId, expression: `(${ELEMENT_AT})(${localPoint.x},${localPoint.y})` });
      if (result.exceptionDetails || !result.result?.objectId) throw new Refusal("element_intercepted");
      const { node } = await this.send(frame, "DOM.describeNode", { objectId: result.result.objectId, depth: 0 });
      const backendNodeId = node?.backendNodeId;
      if (!Number.isSafeInteger(backendNodeId) || node.shadowRoots?.some(root => root.shadowRootType === "closed")) throw new Refusal("element_intercepted");
      let next;
      if (["iframe", "frame"].includes(node.localName)) {
        for (const child of this.mappings.filter(candidate => candidate.parent_id === frame.frame_id)) {
          if (await this.owner(frame, child) === backendNodeId) { next = child; break; }
        }
        if (!next) throw new Refusal("frame_stale");
      }
      if (!next) {
        if (expected) throw new Refusal("element_intercepted");
        return { backendNodeId, frameId: frame.frame_id, frame_point: point };
      }
      if (next.unreadable_reason) throw new Refusal(`frame_${next.unreadable_reason}`);
      localPoint = transformPoint(point, await this.geometry(frame, backendNodeId), true);
      if (next.session_id !== frame.session_id && next.session_id === scope?.session_id) {
        // Check the forward and reverse mappings agreed, but use the original
        // press coordinate rather than its floating-point round trip.
        if (Math.abs(localPoint.x - scopedPoint.x) > 1e-7 || Math.abs(localPoint.y - scopedPoint.y) > 1e-7) throw new Refusal("frame_geometry_unavailable");
        localPoint = scopedPoint;
      }
      if (next.session_id !== frame.session_id) point = localPoint;
      frame = next;
    }
    throw new Refusal("frame_limit");
  }
}
