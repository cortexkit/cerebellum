// Numbers about the person's Actions, and never one of their names: sets,
// Actions, steps, steps that are off, steps that stop for a dialog, steps where
// each of those two can't be read, Actions and steps that can't be read at all,
// the length of the longest name, whether two Actions share set and name, and
// the milliseconds this took. The second line has Adobe's own words for the
// properties of a step, which aren't the person's.

return answer(function () {
    var began = new Date().getTime();
    var items = [0, 0, 0, 0];
    var off = 0, dialogs = 0, offUnread = 0, dialogsUnread = 0, longest = 0, twice = 0;
    var unread = 0;
    var seen = {}, words = {}, properties = [], setName = "";
    walk(function (item, depth) {
        items[depth]++;
        if (!item) {
            unread++;
            return;
        }
        var name = nameOf(item);
        longest = Math.max(longest, name.length);
        if (depth === 1) {
            setName = name;
        } else if (depth === 2) {
            var both = "both " + setName.length + " " + setName + name;
            twice = seen[both] ? 1 : twice;
            seen[both] = true;
        } else {
            var on = isOn(item);
            var dialog = stopsForDialog(item);
            off += on === 0 ? 1 : 0;
            offUnread += on === -1 ? 1 : 0;
            dialogs += dialog === 1 ? 1 : 0;
            dialogsUnread += dialog === -1 ? 1 : 0;
            for (var i = 0; i < item.count; i++) {
                var word = typeIDToStringID(item.getKey(i)) || "unnamed";
                if (!words["word " + word]) {
                    words["word " + word] = true;
                    properties.push(word);
                }
            }
        }
    });
    return [
        items[1], items[2], items[3], off, dialogs, offUnread, dialogsUnread, unread, longest, twice,
        new Date().getTime() - began
    ].join(" ") + "\n" + properties.join(" ");
});
