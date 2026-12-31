const button = document.querySelector("#try-demo");
button.addEventListener("click", async event => {
  if (!event.isTrusted) return;
  button.disabled = true;
  try { await chrome.runtime.sendMessage({ kind: "demo-start" }); }
  catch { /* The worker may have restarted while this page was open. */ }
  finally { button.disabled = false; }
});
