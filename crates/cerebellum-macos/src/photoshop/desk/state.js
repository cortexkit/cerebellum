// How many documents are open, then for each of the check's own: its id, whether
// it is in front, and whether Photoshop counts it as unchanged.

return answer(function () {
    var lines = [String(app.documents.length)];
    var own = ownDocuments();
    var front = app.documents.length > 0 ? app.activeDocument.id : 0;
    for (var i = 0; i < own.length; i++) {
        lines.push([own[i].id, own[i].id === front ? 1 : 0, own[i].saved ? 1 : 0].join(" "));
    }
    return lines.join("\n");
});
