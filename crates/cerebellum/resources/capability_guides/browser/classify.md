## Judging a screenshot

In a program, a `screenshot` reply also carries `image_handle`. Pass it to `tools.llm_classify` in the same run to judge how the page looks. A handle lasts 15 minutes and a run holds 8, so classify as you go. For text, read it from a `snapshot` instead.
