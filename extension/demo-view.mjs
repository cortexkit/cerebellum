const steps = [...document.querySelectorAll("li")];
const found = document.querySelector("#found");
const checked = document.querySelector("#checked");
const status = document.querySelector("#status");
let heartbeat;

const show = ({ step, read, result, active }) => {
  found.hidden = !read;
  checked.hidden = !result;
  for (const [index, item] of steps.entries()) {
    item.classList.toggle("done", index < step - 1);
    if (index === step - 1) item.setAttribute("aria-current", "step");
    else item.removeAttribute("aria-current");
  }
  status.textContent = steps[step - 1]?.textContent ?? "";
  // Chrome can stop an idle worker while the person reads the instructions.
  if (active && !heartbeat) heartbeat = setInterval(() => port.postMessage(null), 20000);
  if (!active && heartbeat) { clearInterval(heartbeat); heartbeat = undefined; }
};

const port = chrome.runtime.connect({ name: "demo-view" });
port.onMessage.addListener(show);
port.onDisconnect.addListener(() => clearInterval(heartbeat));
