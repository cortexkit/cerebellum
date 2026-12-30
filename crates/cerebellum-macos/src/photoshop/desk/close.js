// Close every document of the check without keeping its changes, put the document
// back in front that was there before the check, and remove the check's own set of
// Actions. The answer is how many documents were closed, how many are still open,
// whether the right one is in front, and how many sets are still there.

return answer(function () {
    var own = ownDocuments();
    var closed = 0;
    for (var i = 0; i < own.length; i++) {
        try {
            own[i].close(SaveOptions.DONOTSAVECHANGES);
            closed++;
        } catch (refused) {
            // It is counted as still open below.
        }
    }
    var restored = about === "0" ? 1 : 0;
    for (var j = 0; j < app.documents.length; j++) {
        if (String(app.documents[j].id) === about) {
            if (String(app.activeDocument.id) !== about) {
                app.activeDocument = app.documents[j];
            }
            restored = String(app.activeDocument.id) === about ? 1 : 0;
        }
    }
    return [closed, ownDocuments().length, restored, removeOwnSets()].join(" ");
});
