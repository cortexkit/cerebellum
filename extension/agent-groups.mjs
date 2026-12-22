// The Agent tab groups this extension made or re-adopted, at most one per
// window unless the person moves a whole group into a window that has one.
// A group is known by its Chrome id alone, never by its title or colour, so a
// group the person made and named "Fonso" is not one of them.
//
// When the person moves a whole group to another window, Chrome's documentation
// for tabGroups.onMoved says only that the group "will be removed from one
// window and created in another". Chromium 155's source adds the rest: the tab
// strip passes the group on as one object, so it keeps its id and its members,
// also when that window already has a group, and the two stay two groups.
// tabGroups.onRemoved and then onCreated name the same id, and tabGroups.get
// answers with the new window. A removal event is therefore no proof that a
// group is gone; tabs.mjs asks Chrome before it forgets one.

const RECORD_VERSION = 2;

const validId = id => Number.isSafeInteger(id) && id >= 0;
const validOrder = order => Number.isSafeInteger(order) && order >= 0 ? order : 0;
const newest = (groups, order) => [...groups].reduce((best, group) => !best || group[order] > best[order] ? group : best, null);

export class AgentGroups {
  #groups = new Map();
  // Orders the groups by use. A count, not a time, so two uses never tie.
  #clock = 0;

  constructor(onChange) { this.onChange = onChange; }

  get size() { return this.#groups.size; }
  get(id) { return this.#groups.get(id); }
  has(id) { return this.#groups.has(id); }
  // Whether this very record is still kept, not a later one with its id.
  keeps(group) { return !!group && this.#groups.get(group.id) === group; }
  ids() { return [...this.#groups.keys()]; }
  [Symbol.iterator]() { return [...this.#groups.values()][Symbol.iterator](); }

  // The recorded group that `tab`, as Chrome returned it, is a member of.
  // Its window is not compared: a group is in one window, and right after the
  // person moves it the recorded window id is the outdated one.
  of(tab) { return tab ? this.#groups.get(tab.groupId) : undefined; }

  hasWindow(windowId) { return [...this].some(group => group.windowId === windowId); }

  // The group a tab of this window joins: of two, the one the person touched last.
  inWindow(windowId) { return newest([...this].filter(group => group.windowId === windowId), "touched"); }

  // The group a person or an agent used last, in any window.
  latest() { return newest(this, "used"); }

  add({ id, windowId, touched = 0, used = 0 }) {
    const group = { id, windowId, touched, used };
    this.#clock = Math.max(this.#clock, touched, used);
    this.#groups.set(id, group);
    this.onChange();
    return group;
  }

  forget(group) {
    if (!this.keeps(group)) return false;
    this.#groups.delete(group.id);
    this.onChange();
    return true;
  }

  // The person handed a tab to this group, took one out, moved it or changed it.
  touch(group) { if (group) group.touched = group.used = ++this.#clock; }

  // An agent worked in this group. That never changes which group the button uses.
  use(group) { if (group) group.used = ++this.#clock; }

  // Records where Chrome says the group is now. Returns whether that is news.
  follow(group, windowId) {
    if (group.windowId === windowId || !validId(windowId)) return false;
    group.windowId = windowId;
    this.touch(group);
    this.onChange();
    return true;
  }

  // The stored form. It has no top-level `id`: versions that kept a single
  // group look for one there, find none, and delete the record without
  // adopting a tab. Dropping to such a version therefore releases every tab.
  record(extra = () => ({})) {
    return { version: RECORD_VERSION, groups: [...this].map(group => ({ ...group, ...extra(group) })) };
  }
}

// The groups named by a stored record, of this version or of the one before,
// which kept a single group as the record itself. Anything else names none.
export function recordedGroups(record) {
  if (!record || typeof record !== "object") return [];
  const groups = record.version === undefined ? [record]
    : record.version === RECORD_VERSION && Array.isArray(record.groups) ? record.groups : [];
  return groups.filter(group => validId(group?.id) && validId(group.windowId)).map(group => ({
    id: group.id, windowId: group.windowId,
    touched: validOrder(group.touched), used: validOrder(group.used),
    members: Array.isArray(group.members) ? group.members : [],
  }));
}
