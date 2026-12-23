// Make one of the three documents that have no file. The answer is its id and
// how many artboards or slices Photoshop then counts, or -1 if it can't be read.

function paint() {
    var orange = new SolidColor();
    orange.rgb.red = 230;
    orange.rgb.green = 120;
    orange.rgb.blue = 30;
    // The whole picture, because a smaller field depends on the person's rulers.
    var selection = app.activeDocument.selection;
    selection.selectAll();
    selection.fill(orange);
    selection.deselect();
    return 0;
}

function rectangle(put, top, left, bottom, right) {
    var sides = new ActionDescriptor();
    put(sides, "Top ", top);
    put(sides, "Left", left);
    put(sides, "Btom", bottom);
    put(sides, "Rght", right);
    return sides;
}

function makeOne(kind, fill) {
    var target = new ActionReference();
    target.putClass(stringIDToTypeID(kind));
    var request = new ActionDescriptor();
    request.putReference(charIDToTypeID("null"), target);
    fill(request);
    executeAction(charIDToTypeID("Mk  "), request, DialogModes.NO);
}

function addArtboard(left) {
    makeOne("artboardSection", function (request) {
        var sides = rectangle(function (to, side, value) {
            to.putDouble(charIDToTypeID(side), value);
        }, 0, left, 400, left + 300);
        request.putObject(
            stringIDToTypeID("artboardRect"), stringIDToTypeID("classFloatRect"), sides
        );
    });
}

function addSlice() {
    makeOne("slice", function (request) {
        var sides = rectangle(function (to, side, value) {
            to.putUnitDouble(charIDToTypeID(side), charIDToTypeID("#Pxl"), value);
        }, 100, 160, 300, 480);
        var slice = new ActionDescriptor();
        slice.putEnumerated(
            charIDToTypeID("Type"), stringIDToTypeID("sliceType"), stringIDToTypeID("user")
        );
        slice.putObject(charIDToTypeID("At  "), charIDToTypeID("Rctn"), sides);
        request.putObject(charIDToTypeID("Usng"), stringIDToTypeID("slice"), slice);
    });
}

function count(property, list) {
    try {
        var target = new ActionReference();
        target.putProperty(charIDToTypeID("Prpr"), stringIDToTypeID(property));
        target.putEnumerated(
            charIDToTypeID("Dcmn"), charIDToTypeID("Ordn"), charIDToTypeID("Trgt")
        );
        var found = executeActionGet(target).getObjectValue(stringIDToTypeID(property));
        return found.getList(stringIDToTypeID(list)).count;
    } catch (unreadable) {
        return -1;
    }
}

function fillIn() {
    if (about === "desk-unsaved") {
        return paint();
    }
    if (about === "desk-artboards") {
        addArtboard(0);
        addArtboard(400);
        return count("artboards", "list");
    }
    paint();
    addSlice();
    return count("slices", "slices");
}

return answer(function () {
    if (about !== "desk-unsaved" && about !== "desk-artboards" && about !== "desk-slices") {
        throw new Error("not a document of the check");
    }
    var fill = about === "desk-artboards" ? DocumentFill.TRANSPARENT : DocumentFill.WHITE;
    var doc = app.documents.add(
        new UnitValue(640, "px"), new UnitValue(400, "px"), 72, about, NewDocumentMode.RGB, fill
    );
    try {
        return doc.id + " " + fillIn();
    } catch (error) {
        // Without its id in an answer, nothing could close it later.
        doc.close(SaveOptions.DONOTSAVECHANGES);
        throw error;
    }
});
