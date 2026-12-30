// Open one file of the check. The answer is the document's id.

return answer(function () {
    if (!/^(one|two)\/desk-[a-z0-9-]+\.psd$/.test(about)) {
        throw new Error("not a file of the check");
    }
    return app.open(new File(folder + "/" + about)).id;
});
