# Desktop apps on Linux (X11)

How Browser and Computer Use reaches the screen on an X11 desktop, for technical readers. What a Fonso can do there is on the [module page](module/cerebellum.md#features).

## Which X server it talks to

On Linux X11, desktop connections use only the filesystem socket `/tmp/.X11-unix/X<N>`, including the X RECORD connection used to check mouse delivery. Each new connection checks that the socket and server are the ones bound to the active logind session. An X server restart requires a fresh session check. A root-owned X server is refused, including when a setuid `Xorg.wrap` starts Xorg as root.

If logind leaves `Display` empty, the user manager may supply a display only if the socket peer is the distribution's package-owned Xorg (`/usr/lib/xorg/Xorg` or `/usr/libexec/Xorg`). This rules out nested servers such as Xephyr and Xvfb, but doesn't distinguish a second real Xorg with a dummy driver if the same user runs it in the same logind session. On kernels before Linux 6.5 that lack `SO_PEERPIDFD`, the peer's process start time is checked instead; a PID could still be reused between the initial socket credential read and opening its process directory.

## Typing with the app in front

When X11 typing brings an app forward, no new key down is committed after +950 ms from the front request. A committed down's write uses the 1 s I/O bound and can complete after the commit cutoff. These deadlines do not guarantee delivery or a maximum time holding the X server grab. If a later down is refused, earlier taps or modifiers may already have posted. Cleanup attempts matching releases and a checked ungrab; release or restore can remain unconfirmed, and the previous window may not be restored.

Cleanup releases are the one exception to the focus checks. When typing stops partway, cerebellum still tries to release every key the action may have pressed, even if another window now has the keyboard focus, because a key left held would be worse. A release doesn't type a character but can still reach that window, and it isn't always confirmed. A key whose press is known never to have been written is not released.

## Switching back to your window

The switch back to the previous window is reported as restored only when one consistent reading of the X server, taken while it is briefly frozen, shows the previous window active and holding the keyboard focus. Otherwise cerebellum keeps watching for a short time and switches back later only on the same proof; the reply then says the switch back may still finish after it. The window manager can refuse, and the watch can end without switching. A program running as you that moves the keyboard focus directly, without the window manager, can be missed by these checks.

**Late focus restoration on Linux (X11):** A new call on either app can stop and wait for an earlier focus-restoration watch. A successful wait means the watch won't send any more requests. It doesn't mean the window manager has acted on a request already sent: X11's `SendEvent` acknowledgment comes from the X server, not the window manager.

## Mouse takeover

**Mouse takeover on Linux (X11)** has two limits that come from X11 itself:

- If another program has grabbed the mouse, a click can reach that program instead of the app. This is usually reported as an unknown result, but not every case can be detected.
- Cerebellum tries to place a small window under the pointer so a button release can't land in the wrong window. If it can't, it still tries the release, without that window and without holding the display, so another program can redirect it. If it sees that the mouse it pressed with has changed, it doesn't send the release. In these cases a button can stay held, and the result is reported as unknown.

After an unknown result, the Fonso is told to read the screen again before it retries.
