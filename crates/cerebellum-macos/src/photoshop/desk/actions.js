// The Actions panel. Everything of the person's is only read. The check has one
// set of its own, which it loads and removes again.

var OWN_SET = "ck desk check";

function read(set, action, step) {
    var target = new ActionReference();
    if (step) {
        target.putIndex(stringIDToTypeID("command"), step);
    }
    if (action) {
        target.putIndex(stringIDToTypeID("action"), action);
    }
    target.putIndex(stringIDToTypeID("actionSet"), set);
    try {
        return executeActionGet(target);
    } catch (none) {
        return null;
    }
}

function nameOf(item) {
    return item.getString(stringIDToTypeID("name"));
}

function childrenOf(item) {
    return item.getInteger(stringIDToTypeID("numberOfChildren"));
}

// The places of the check's own sets. Photoshop doesn't say how many sets there
// are, so the first place without one is the end.
function ownSets() {
    var own = [];
    for (var set = 1, item = read(set); item; item = read(++set)) {
        if (nameOf(item) === OWN_SET) {
            own.push(set);
        }
    }
    return own;
}

// Remove the check's own sets, and answer how many are still there. More than
// one can only come from an earlier run that couldn't clean up.
function removeOwnSets() {
    for (var left = ownSets().length; left > 0; left--) {
        var target = new ActionReference();
        target.putName(stringIDToTypeID("actionSet"), OWN_SET);
        var request = new ActionDescriptor();
        request.putReference(charIDToTypeID("null"), target);
        try {
            executeAction(charIDToTypeID("Dlt "), request, DialogModes.NO);
        } catch (refused) {
            // It is counted as still there below.
        }
    }
    return ownSets().length;
}
