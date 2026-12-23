// Load the check's own set of Actions, whose file lies beside the documents. The
// answer is how many sets with its name there are then.

return answer(function () {
    if (about !== "check.atn") {
        throw new Error("not a file of the check");
    }
    removeOwnSets();
    app.load(new File(folder + "/" + about));
    return ownSets().length;
});
