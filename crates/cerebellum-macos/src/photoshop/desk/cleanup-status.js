// Count only. Never change selection, open a document, run an Action or
// suppress a dialog while checking whether earlier cleanup has finished.
(function () {
    var count = 0, own = 0, actions = 0;
    var kind = stringIDToTypeID("actionSet");
    for (var n = 1; n <= 1000; n++) {
        var target = new ActionReference();
        target.putIndex(kind, n);
        var item;
        try {
            item = executeActionGet(target);
        } catch (end) {
            return [app.documents.length, count, actions, own].join(" ");
        }
        count++;
        if (item.getString(stringIDToTypeID("name")) === "ck desk check") own++;
        actions += item.getInteger(stringIDToTypeID("numberOfChildren"));
    }
    return "incomplete";
})();
