// The Actions of the check's own set, in their order. Each line has the name of
// one, how many steps it has, and the names of its first three steps, with tabs
// in between.

return answer(function () {
    var sets = ownSets();
    if (sets.length !== 1) {
        throw new Error("the check's set isn't there once");
    }
    var lines = [];
    var actions = childrenOf(read(sets[0]));
    for (var action = 1; action <= actions; action++) {
        var item = read(sets[0], action);
        var steps = childrenOf(item);
        var line = [nameOf(item), steps];
        for (var step = 1; step <= Math.min(3, steps); step++) {
            line.push(nameOf(read(sets[0], action, step)));
        }
        lines.push(line.join("\t"));
    }
    return lines.join("\n");
});
