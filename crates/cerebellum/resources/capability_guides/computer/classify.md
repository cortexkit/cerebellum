## Judging a picture

Inside a program, a `read_state` with `include_image` also carries a top-level `image_handle`. Pass it to `tools.llm_classify` in the same run to judge what the window looks like. A handle lasts 15 minutes, and a run keeps at most 8, so classify each picture as you go. When text matters, read it from `state_text` and put it in the item's `state` too.
