// Numbers about all Actions, the person's included, and never one of their names:
// sets, Actions, steps, Actions and steps that can't be read, the length of the
// longest name, whether two Actions share set and name, and the milliseconds this
// took.

return answer(function () {
    var began = new Date().getTime();
    var actions = 0, steps = 0, unread = 0, longest = 0, twice = 0;
    var seen = {};
    function look(item) {
        if (!item) {
            unread++;
            return "";
        }
        var name = nameOf(item);
        longest = Math.max(longest, name.length);
        return name;
    }
    for (var set = 1, setItem = read(set); setItem; setItem = read(++set)) {
        var setName = look(setItem);
        for (var action = 1; action <= childrenOf(setItem); action++) {
            var actionItem = read(set, action);
            var both = "both " + setName.length + " " + setName + look(actionItem);
            actions++;
            if (!actionItem) {
                continue;
            }
            twice = seen[both] ? 1 : twice;
            seen[both] = true;
            for (var step = 1; step <= childrenOf(actionItem); step++) {
                steps++;
                look(read(set, action, step));
            }
        }
    }
    return [
        set - 1, actions, steps, unread, longest, twice, new Date().getTime() - began
    ].join(" ");
});
