# Install check

This test ability checks that installing abilities works. When turning it on,
pick `https://example.com`. Run `page.title` with `{}` to read the page title in
the ability's own browser session. It does not click, type, or read any other site.

In a program, call `page.title` through the `install_check` namespace:

```js
return await tools.install_check.page_title({});
```
