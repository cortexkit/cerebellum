// Put one document of the check in front of the others inside Photoshop. The
// answer is the id of the document that is in front then.

return answer(function () {
    var own = ownDocuments();
    for (var i = 0; i < own.length; i++) {
        if (String(own[i].id) === about) {
            app.activeDocument = own[i];
        }
    }
    return app.activeDocument.id;
});
