// Keep Photoshop busy for 20 seconds. It never pauses, because Photoshop could
// answer other programs during a pause.

return answer(function () {
    var began = new Date().getTime();
    var now = began;
    while (now - began < 20000) {
        now = new Date().getTime();
    }
    return now - began;
});
