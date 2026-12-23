// How many documents are open, then for each of the check's own: its id, whether
// it is in front, whether Photoshop counts it as unchanged, and how many entries
// its history has.

return answer(function () {
    var lines = [String(app.documents.length)];
    var own = ownDocuments();
    var front = app.documents.length > 0 ? app.activeDocument.id : 0;
    for (var i = 0; i < own.length; i++) {
        var doc = own[i];
        var history = -1;
        try {
            history = doc.historyStates.length;
        } catch (unreadable) {
            // Then it stays -1.
        }
        lines.push([
            doc.id, doc.id === front ? 1 : 0, doc.saved ? 1 : 0, history
        ].join(" "));
    }
    return lines.join("\n");
});
