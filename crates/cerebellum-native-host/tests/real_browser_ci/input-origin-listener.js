// Loaded into a CDP isolated world on the probe's own blank tab.
(() => {
  document.body.innerHTML = `
    <button id="pointer" style="position:fixed;left:8px;top:8px;width:144px;height:60px">Pointer target</button>
    <div style="margin-top:76px">
      <input id="edit" aria-label="Edit">
      <button id="activate">Activate</button>
      <input id="toggle" type="checkbox" aria-label="Toggle">
      <form><input id="implicit" aria-label="Implicit submit"><button id="implicit-submit" type="submit">Submit</button></form>
      <textarea id="multiline" aria-label="Multiline"></textarea>
      <div id="editable" contenteditable="true" style="white-space:pre-wrap"></div>
      <form id="single-form"><input id="single" value="unchanged" aria-label="Single line"><button type="submit">Submit</button></form>
    </div>`;
  let singleSubmissions = 0;
  document.addEventListener("submit", event => {
    if (event.target.id === "single-form") singleSubmissions++;
    event.preventDefault();
  }, true);

  const kinds = ["pointerdown", "mousedown", "pointerup", "mouseup", "click", "dblclick", "wheel",
    "keydown", "keypress", "keyup", "beforeinput", "input"];
  const channel = new MessageChannel();
  let serial = 0;
  let active;
  channel.port1.onmessage = ({ data }) => {
    if (active?.id === data) active.anchorWindowOpen = false;
  };

  for (const kind of kinds) addEventListener(kind, event => {
    const sample = active;
    if (!sample) return;
    const startsAnchorWindow = sample.anchorRow === null && event.isTrusted && event.type === sample.anchorKind;
    const beforeMessageChannelClear = sample.anchorRow === null ? null : sample.anchorWindowOpen;
    const beforeAnchorListenerReturn = sample.anchorRow === null ? null : sample.anchorListenerOpen;
    const rowIndex = sample.rows.length;
    sample.rows.push(null);
    if (startsAnchorWindow) {
      sample.anchorRow = rowIndex;
      sample.anchorWindowOpen = true;
      sample.anchorListenerOpen = true;
    }
    try {
      if (startsAnchorWindow) channel.port2.postMessage(sample.id);
      const now = Date.now();
      const clockOrigin = now - performance.now();
      const eventEpoch = performance.timeOrigin + event.timeStamp;
      const stamp = sample.referenceStampMs;
      const stampError = stamp === null ? null : eventEpoch - stamp;
      sample.rows[rowIndex] = {
        kind: event.type,
        targetId: event.target?.id ?? null,
        trusted: event.isTrusted,
        timestampMs: event.timeStamp,
        performanceTimeOriginMs: performance.timeOrigin,
        eventEpochMs: eventEpoch,
        dateMinusPerformanceNowMs: clockOrigin,
        eventEpochMinusStampMs: stampError,
        markConvertedErrorMs: stamp === null ? null : event.timeStamp - (stamp - sample.markOriginMs),
        edgeConvertedErrorMs: stamp === null || sample.edgeOriginMs === null ? null : event.timeStamp - (stamp - sample.edgeOriginMs),
        dateMinusPerformanceNowMinusStampMs: stamp === null ? null : clockOrigin - stamp,
        wallDerivedEventMinusStampMs: stamp === null ? null : clockOrigin + event.timeStamp - stamp,
        eventAgeMs: now - eventEpoch,
        withinOneMsOfStamp: stampError === null ? null : Math.abs(stampError) <= 1,
        closeToNow: Math.abs(now - eventEpoch) <= 1000,
        startsAnchorWindow,
        beforeMessageChannelClear,
        beforeAnchorListenerReturn,
        ...(event.type === "click" ? { detail: event.detail } : {}),
        ...(event.type === "beforeinput" || event.type === "input" ? { inputType: event.inputType ?? null, inputData: event.data ?? null } : {}),
        ...(event.type.startsWith("key") ? { key: event.key, code: event.code } : {}),
        ...(event.type === "wheel" ? { wheel: { deltaX: event.deltaX, deltaY: event.deltaY, deltaMode: event.deltaMode } } : {}),
      };
    } finally {
      if (startsAnchorWindow) sample.anchorListenerOpen = false;
    }
  }, { capture: true, passive: true });

  globalThis.inputOriginProbe = {
    singleSubmissions: () => singleSubmissions,
    prepare({ focus, anchorKind, referenceStampMs }) {
      if (focus !== null) {
        const element = document.getElementById(focus);
        element.focus({ preventScroll: true });
        if (document.activeElement !== element) throw new Error(`Could not focus fixture control: ${focus}`);
      }
      const markOriginMs = Date.now() - performance.now();
      // The extension sentinel's own millisecond-edge measurement of the same
      // offset, when the probe loaded it into this world; null without a
      // clean edge, as when the sentinel would refuse the stamp.
      const edgeOriginMs = globalThis.inputOriginEdgeOffset?.() ?? null;
      active = { id: ++serial, referenceStampMs, markOriginMs, edgeOriginMs, anchorKind, rows: [], anchorRow: null, anchorWindowOpen: false, anchorListenerOpen: false };
      return true;
    },
    // Keep recording through a separate task so that a late event can be
    // observed even after the MessageChannel callback has cleared the flag.
    collect: () => new Promise(resolve => setTimeout(() => {
      const { rows, anchorRow, anchorWindowOpen, markOriginMs, edgeOriginMs } = active;
      active = undefined;
      resolve({ rows, anchorRow, anchorWindowOpen, markOriginMs, edgeOriginMs });
    }, 100)),
  };
})();
