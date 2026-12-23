// Reading the Actions panel. Nothing here changes it or runs an Action.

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

// Call `see` for each set, Action and step, from the outside to the inside, with
// 1, 2 or 3 for which of them it is. An Action or a step that can't be read is
// null. Photoshop doesn't say how many sets there are, so the first number
// without one is the end.
function walk(see) {
    for (var set = 1, setItem = read(set); setItem; setItem = read(++set)) {
        see(setItem, 1);
        for (var action = 1; action <= childrenOf(setItem); action++) {
            var actionItem = read(set, action);
            see(actionItem, 2);
            for (var step = 1; actionItem && step <= childrenOf(actionItem); step++) {
                see(read(set, action, step), 3);
            }
        }
    }
}

// 1 or 0, or -1 if the step has none of these properties. Adobe doesn't document
// them, so several possible names are tried.
function flag(step, names) {
    for (var i = 0; i < names.length; i++) {
        var key = stringIDToTypeID(names[i]);
        if (!step.hasKey(key)) {
            continue;
        }
        var kind = step.getType(key);
        if (kind === DescValueType.BOOLEANTYPE) {
            return step.getBoolean(key) ? 1 : 0;
        }
        if (kind === DescValueType.INTEGERTYPE) {
            return step.getInteger(key) ? 1 : 0;
        }
        if (kind === DescValueType.ENUMERATEDTYPE) {
            var value = typeIDToStringID(step.getEnumerationValue(key));
            return value === "display" || value === "displayDialogs" ? 1 : 0;
        }
    }
    return -1;
}

function isOn(step) {
    return flag(step, ["enabled"]);
}

function stopsForDialog(step) {
    return flag(step, ["withDialog", "hasDialog", "dialogs", "dialogMode", "dialogOptions"]);
}
