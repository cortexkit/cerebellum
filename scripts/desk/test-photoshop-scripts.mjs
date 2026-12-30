// Runs the fixed scripts of the attended Photoshop check in a pretend Photoshop.
// The real one runs an older language, so this shows what the scripts do, and
// the Rust test of their text checks that they use nothing newer.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const source = new URL("../../crates/cerebellum-macos/src/photoshop/", import.meta.url);
const read = (file) => readFileSync(new URL(file, source), "utf8");

// The texts exactly as the program puts them together.
const program = read("desk.rs");
const [, before, after] = program.match(
    /concat!\(\s*"([^"]*)",\s*include_str!\("desk\/common\.js"\),\s*\$\(\$include\)\+,\s*"([^"]*)"/,
);
const unescaped = (text) => text.replaceAll("\\n", "\n");
const scripts = {};
for (const [, name, files] of program.matchAll(/Self::(\w+) => script!\(((?:\s*include_str!\("[^"]+"\),?)+)\s*\)/g)) {
    const parts = [...files.matchAll(/"([^"]+)"/g)].map(([, file]) => read(file));
    scripts[name] = unescaped(before) + read("desk/common.js") + parts.join("") + unescaped(after);
}
assert.equal(Object.keys(scripts).length, 9);
const [, cleanup] = program.match(/Self::CleanupStatus => include_str!\("([^"]+)"\)/);
scripts.CleanupStatus = read(cleanup);

// The set of the check has one name in the scripts and in both programs.
const [, OWN_SET] = read("desk/actions.js").match(/var OWN_SET = "([^"]+)"/);
assert(program.includes(`const OWN: &str = "${OWN_SET}";`));
const example = new URL("../../crates/cerebellum/examples/photoshop_desk_check/", import.meta.url);
const actions = readFileSync(new URL("actions.rs", example), "utf8");
assert(actions.includes(`pub const OWN_SET: &str = "${OWN_SET}";`));
const [, ACTIONS_FILE] = actions.match(/pub const ACTIONS_FILE: &str = "([^"]+)"/);

const FOLDER = "/private/tmp/cereb-desk/photoshop.a/documents";

class Reference {
    parts = {};
    putIndex(kind, index) { this.parts[kind] = index; }
    putClass(kind) { this.kind = kind; }
    putName(kind, name) { this.kind = kind; this.name = name; }
    putProperty(kind, name) { this.property = name; }
    putEnumerated() {}
}

class Descriptor {
    values = {};
}
for (const kind of ["Double", "UnitDouble", "Enumerated", "Object", "Reference"]) {
    Descriptor.prototype[`put${kind}`] = function (key, ...value) { this.values[key] = value; };
}

/// The answer of a read in the Actions panel.
class Item {
    constructor(values) { this.values = values; }
    getString(key) { return this.values[key]; }
    getInteger(key) { return this.values[key]; }
}

class Photoshop {
    documents = [];
    displayDialogs = "the person's setting";
    actionSets = [];
    dialogsWhileWorking = new Set();
    #active;
    #next = 1;

    constructor() {
        const app = this;
        this.documents.add = (width, height, resolution, name) => {
            app.work();
            return app.addDocument({ name });
        };
    }

    work() { this.dialogsWhileWorking.add(this.displayDialogs); }

    get activeDocument() {
        assert(this.#active, "no document is open");
        return this.#active;
    }

    set activeDocument(doc) {
        this.work();
        this.#active = doc;
    }

    addDocument({ name, file }) {
        const app = this;
        const doc = {
            id: this.#next++,
            name,
            saved: Boolean(file),
            artboards: 0,
            slices: 0,
            get fullName() {
                if (!file) throw new Error(`${name} has no file`);
                return { fsName: file };
            },
            selection: { selectAll() {}, deselect() {}, fill() { doc.painted = true; } },
            close(option) {
                app.work();
                assert.equal(option, "without saving");
                if (doc.refusesToClose) throw new Error(`${name} stays open`);
                app.documents.splice(app.documents.indexOf(doc), 1);
                if (app.#active === doc) app.#active = app.documents[0];
            },
        };
        this.documents.push(doc);
        this.#active = doc;
        return doc;
    }

    open(file) {
        this.work();
        return this.addDocument({ name: file.path.split("/").pop(), file: file.path });
    }

    /// Load a set of Actions, as from a file of the check.
    load(file) {
        this.work();
        this.loaded = file.path;
        this.actionSets.push({ name: OWN_SET, actions: [
            { name: "Invert once", steps: [{ name: "Invert" }] },
            { name: "Long", steps: ["a", "b", "c", "d"].map((name) => ({ name })) },
        ] });
    }

    execute(event, request) {
        this.work();
        if (event === "Dlt ") {
            const { kind, name } = request.values.null[0];
            assert.equal(kind, "actionSet");
            const at = this.actionSets.findIndex((set) => set.name === name);
            if (at < 0 || this.keepsActions) throw new Error("not available");
            this.actionSets.splice(at, 1);
            return;
        }
        if (this.failsToMake) throw new Error("it can't be made");
        const kind = request.values.null[0].kind;
        this.activeDocument[kind === "slice" ? "slices" : "artboards"]++;
    }

    get(reference) {
        const { command, action, actionSet } = reference.parts;
        if (reference.property) {
            const count = this.activeDocument[reference.property];
            return { getObjectValue: () => ({ getList: () => ({ count }) }) };
        }
        const set = this.actionSets[actionSet - 1];
        const one = action ? set.actions[action - 1] : set;
        const item = command ? one.steps[command - 1] : one;
        if (!item || item.unreadable) throw new Error("not available");
        const children = command ? {} : { numberOfChildren: (item.actions ?? item.steps).length };
        return new Item({ name: item.name, itemIndex: 1, ...children });
    }

    run(name, about = "", { made = [], folder = FOLDER } = {}) {
        const same = (value) => value;
        return vm.runInNewContext(scripts[name], {
            app: this,
            arguments: [folder, made.join(","), String(about)],
            DialogModes: { NO: "no dialogs" },
            SaveOptions: { DONOTSAVECHANGES: "without saving" },
            NewDocumentMode: {},
            DocumentFill: {},
            UnitValue: class {},
            SolidColor: class { rgb = {}; },
            File: class { constructor(path) { this.path = path; } },
            ActionReference: Reference,
            ActionDescriptor: Descriptor,
            charIDToTypeID: same,
            stringIDToTypeID: same,
            typeIDToStringID: same,
            executeAction: (event, request) => this.execute(event, request),
            executeActionGet: (reference) => this.get(reference),
        });
    }
}

/// The person has a saved and an unsaved document, both with a name of the check.
function withPerson() {
    const app = new Photoshop();
    app.addDocument({ name: "desk-same.psd", file: "/Users/me/desk-same.psd" });
    const front = app.addDocument({ name: "desk-unsaved" });
    return { app, front, before: [...app.documents] };
}

function test(name, body) {
    body();
    console.log(`ok - ${name}`);
}

test("the cleanup check counts documents and Actions without changing Photoshop", () => {
    const { app, before, front } = withPerson();
    app.actionSets.push({ name: "Other", actions: [{}, {}] });
    Object.defineProperty(app, "displayDialogs", {
        set() { throw new Error("changed the dialog setting"); },
    });
    assert.equal(app.run("CleanupStatus"), "2 1 2 0");
    app.actionSets.push({ name: OWN_SET, actions: [{}] });
    assert.equal(app.run("CleanupStatus"), "2 2 3 1");
    assert.equal(app.actionSets.length, 2);
    assert.deepEqual([...app.documents], before);
    assert.equal(app.activeDocument, front);
    assert.equal(app.dialogsWhileWorking.size, 0);
});

test("only the check's documents are closed, and the person's is in front again", () => {
    const { app, front, before } = withPerson();
    const made = ["desk-unsaved", "desk-artboards", "desk-slices"].map((name) =>
        app.run("Make", name).split(" ").map(Number));
    assert.deepEqual(made.map(([, parts]) => parts), [0, 2, 1]);
    const ids = made.map(([id]) => id);
    const same = ["one/desk-same.psd", "two/desk-same.psd"].map((file) => app.run("Open", file));
    for (const id of same) {
        assert.equal(app.run("Front", id, { made: ids }), id);
        assert.equal(app.activeDocument.id, Number(id));
    }
    assert.equal(app.run("Front", front.id, { made: ids }), same[1], "the person's came to the front");

    const [open, ...own] = app.run("State", "", { made: ids }).split("\n");
    assert.equal(open, "7");
    assert.deepEqual(own.map((line) => line.split(" ")[0]), [...ids.map(String), ...same]);

    assert.equal(app.run("Close", front.id, { made: ids }), "5 0 1 0");
    assert.deepEqual([...app.documents], before);
    assert.equal(app.activeDocument, front);
    // Again, as after an answer that never arrived.
    assert.equal(app.run("Close", front.id, { made: ids }), "0 0 1 0");
    assert.deepEqual([...app.documents], before);
    assert.deepEqual([...app.dialogsWhileWorking], ["no dialogs"]);
});

test("a name, a folder with a similar name and another check's folder aren't the check's own", () => {
    const { app, front } = withPerson();
    for (const file of [
        `${FOLDER}-old/one/desk-same.psd`,
        "/private/tmp/cereb-desk/photoshop.b/documents/one/desk-same.psd",
        `${FOLDER}/../desk-same.psd`,
        "/tmp/desk-same.psd",
    ]) {
        app.addDocument({ name: "desk-same.psd", file });
    }
    // The same folder by its other name is.
    app.addDocument({ name: "x", file: `${FOLDER.replace("/private", "")}/one/x.psd` });
    const before = app.documents.length;
    assert.equal(app.run("Close", front.id), "1 0 1 0");
    assert.equal(app.documents.length, before - 1);
});

test("a wrong folder makes no document the check's own", () => {
    for (const folder of ["", "/", "/tmp", "/Users/me", "/tmp/cereb-desk", "/tmp/cereb-desk/a/b/documents"]) {
        const { app, front, before } = withPerson();
        for (const name of ["Close", "Front", "State", "Make", "Open", "LoadActions"]) {
            assert.match(app.run(name, front.id, { folder }), /^failed /);
        }
        assert.deepEqual([...app.documents], before);
        assert.equal(app.displayDialogs, "the person's setting");
    }
});

test("only the check's files are opened", () => {
    const { app, before } = withPerson();
    for (const file of ["../secret.psd", "one/../../desk-a.psd", "/Users/me/a.psd", "one/other.psd"]) {
        assert.match(app.run("Open", file), /^failed /);
    }
    assert.deepEqual([...app.documents], before);
});

test("an error is only a number and a line, and the person's setting comes back", () => {
    const { app, before } = withPerson();
    app.failsToMake = true;
    const answer = app.run("Make", "desk-slices");
    assert.match(answer, /^failed \S+ \S+$/);
    assert.deepEqual([...app.documents], before, "a document without an answered id stays open");
    assert.equal(app.displayDialogs, "the person's setting");
});

test("a document that doesn't close is counted, and the front one is still restored", () => {
    const { app, front } = withPerson();
    app.addDocument({ name: "x", file: `${FOLDER}/one/x.psd` }).refusesToClose = true;
    assert.equal(app.run("Close", front.id), "0 1 1 0");
    assert.equal(app.activeDocument, front);
});

test("without a document of the person, nothing has to come to the front", () => {
    const app = new Photoshop();
    const [id] = app.run("Make", "desk-unsaved").split(" ");
    assert.equal(app.run("Close", 0, { made: [id] }), "1 0 1 0");
    assert.equal(app.run("State"), "0");
});

const steps = (...names) => names.map((name) => ({ name }));
const SECRET = "Web banner for Zoë";

test("the Actions are counted without a name of the person's", () => {
    const { app, before } = withPerson();
    app.actionSets = [
        { name: "Default Actions", actions: [{ name: "a", steps: steps("Make", "Fill") }] },
        {
            name: SECRET,
            actions: [
                { name: SECRET, steps: steps("Save", "Close") },
                { name: SECRET, steps: [{ unreadable: true }] },
                { unreadable: true, steps: [] },
            ],
        },
    ];
    const counted = app.run("CountActions").split(" ").map(Number);
    // Sets, Actions, steps, unread, longest name, two with the same name.
    assert.deepEqual(counted.slice(0, 6), [2, 4, 5, 2, SECRET.length, 1]);
    assert.equal(counted.length, 7);
    assert.deepEqual([...app.documents], before);
});

test("the check's Actions are loaded once, listed in order and removed, and no others", () => {
    const { app, front } = withPerson();
    const similar = { name: OWN_SET.toUpperCase(), actions: [] };
    const persons = [{ name: SECRET, actions: [{ name: "a", steps: steps("Save") }] }, similar];
    // One set was left by a check that couldn't clean up.
    app.actionSets = [persons[0], { name: OWN_SET, actions: [] }, similar];
    assert.equal(app.run("LoadActions", ACTIONS_FILE), "1");
    assert.equal(app.loaded, `${FOLDER.replace("/private", "")}/${ACTIONS_FILE}`);
    assert.equal(app.run("OwnActions"), "Invert once\t1\tInvert\nLong\t4\ta\tb\tc");

    app.keepsActions = true;
    assert.equal(app.run("Close", front.id), "0 0 1 1");
    app.keepsActions = false;
    assert.equal(app.run("Close", front.id), "0 0 1 0");
    assert.deepEqual(app.actionSets, persons);
    // Without the set, or with another file, nothing happens.
    assert.match(app.run("OwnActions"), /^failed /);
    assert.match(app.run("LoadActions", "../other.atn"), /^failed /);
    assert.deepEqual(app.actionSets, persons);
    assert.deepEqual([...app.dialogsWhileWorking], ["no dialogs"]);
    assert.equal(app.displayDialogs, "the person's setting");
});
