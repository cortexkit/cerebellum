// The start of every script of the attended desk check. The scripts are part of
// the program and never change while it runs. They get three texts beside them:
// the folder of the check's documents, the ids of the documents that make.js
// has made, joined by commas, and what this one script is about.
//
// The program puts each script into one function and calls it with those texts as
// `given`, so nothing of it stays behind in Photoshop.
//
// Photoshop runs a language from before 2009, so there is no `let`, no
// `indexOf` on lists and no JSON.

var folder = plainPath(String(given[0]));
var made = String(given[1]).split(",");
var about = String(given[2]);

// macOS shows /tmp under both names.
function plainPath(path) {
    return path.indexOf("/private/tmp/") === 0 ? path.substr(8) : path;
}

// A document belongs to the check only if make.js made it, or if its file lies
// in the check's own folder. Its name says nothing: a person can have a document
// with the same one.
function isOwn(doc) {
    var id = String(doc.id);
    for (var i = 0; i < made.length; i++) {
        if (made[i] === id) {
            return true;
        }
    }
    var path;
    try {
        path = plainPath(doc.fullName.fsName);
    } catch (never) {
        // It was never saved, so it has no file.
        return false;
    }
    return path.indexOf(folder + "/") === 0 && path.indexOf("/..") === -1;
}

function ownDocuments() {
    var own = [];
    for (var i = 0; i < app.documents.length; i++) {
        if (isOwn(app.documents[i])) {
            own.push(app.documents[i]);
        }
    }
    return own;
}

// Do the work without a dialog, and put the person's setting back. An error is
// answered with its number and line, because its text could name a document.
function answer(work) {
    var result;
    var dialogs = app.displayDialogs;
    app.displayDialogs = DialogModes.NO;
    try {
        // An empty or short folder would make every document the check's own.
        if (!/^\/tmp\/cereb-desk\/[^\/]+\/documents$/.test(folder)) {
            throw new Error("not a folder of the check");
        }
        result = String(work());
    } catch (error) {
        result = "failed " + Number(error.number) + " " + Number(error.line);
    } finally {
        app.displayDialogs = dialogs;
    }
    return result;
}
