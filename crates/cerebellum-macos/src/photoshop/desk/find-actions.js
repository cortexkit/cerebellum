// Look for Actions by a set and names that are part of the program, one in each
// line of what this is about. The answer is how many sets have that name, and
// for each Action how many have its name, its steps, how many stop for a dialog
// (-1 if that can't be read for one of them), how many are off (the same), and
// how many could do something outside the document.

// A person may have changed one of Adobe's Actions. A step with a name like these
// can reach a file, a printer, a setting, another Action or another document.
function reachesOutside(name) {
    return (/^(save|close|open|export|print|place|delete|revert|batch|play|stop)/i).test(name) ||
        (/^(menu|insert|file|automate|script|purge|new|link|package)/i).test(name) ||
        (/^(make|duplicate|select|set|move) .*(document|image|preference|action|menu)/i).test(name);
}

return answer(function () {
    var wanted = about.split("\n");
    var sets = 0, inSet = false, current = 0, found = [];
    for (var i = 1; i < wanted.length; i++) {
        found[i] = [0, 0, 0, 0, 0];
    }
    walk(function (item, depth) {
        var name = item ? nameOf(item) : "";
        if (depth === 1) {
            inSet = name === wanted[0];
            sets += inSet ? 1 : 0;
        } else if (depth === 2) {
            current = 0;
            for (var i = 1; inSet && i < wanted.length; i++) {
                if (wanted[i] === name) {
                    current = i;
                    found[i][0]++;
                }
            }
        } else if (current && !item) {
            // Nobody knows what this step does.
            found[current][1]++;
            found[current][4]++;
        } else if (current) {
            var one = found[current];
            var dialog = stopsForDialog(item);
            var on = isOn(item);
            one[1]++;
            one[2] = dialog === -1 || one[2] === -1 ? -1 : one[2] + dialog;
            one[3] = on === -1 || one[3] === -1 ? -1 : one[3] + 1 - on;
            one[4] += reachesOutside(name) ? 1 : 0;
        }
    });
    var lines = [String(sets)];
    for (var j = 1; j < found.length; j++) {
        lines.push(found[j].join(" "));
    }
    return lines.join("\n");
});
