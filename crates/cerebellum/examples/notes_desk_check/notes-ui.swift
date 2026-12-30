import AppKit
import ApplicationServices

let bundle = "com.apple.Notes"

func value(_ element: AXUIElement, _ attribute: String) -> CFTypeRef? {
    var answer: CFTypeRef?
    if AXUIElementCopyAttributeValue(element, attribute as CFString, &answer) == .success {
        return answer
    }
    return nil
}

func element(_ answer: CFTypeRef?) -> AXUIElement? {
    guard let answer, CFGetTypeID(answer) == AXUIElementGetTypeID() else { return nil }
    return (answer as! AXUIElement)
}

func string(_ item: AXUIElement, _ key: String) -> String? { value(item, key) as? String }
func children(_ item: AXUIElement, _ key: String = "AXChildren") -> [AXUIElement] {
    value(item, key) as? [AXUIElement] ?? []
}

func frontIsNotes() -> Bool { NSWorkspace.shared.frontmostApplication?.bundleIdentifier == bundle }

func until(_ seconds: TimeInterval, _ ready: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(seconds)
    repeat {
        if ready() { return true }
        RunLoop.current.run(until: Date().addingTimeInterval(0.02))
    } while Date() < deadline
    return false
}

func walk(_ roots: [AXUIElement], _ match: (AXUIElement) -> Bool) -> AXUIElement? {
    let deadline = Date().addingTimeInterval(1)
    var pending = Array(roots.reversed())
    var visited = Set<AXUIElement>()
    while let next = pending.popLast(), visited.count < 4096, Date() < deadline {
        if !visited.insert(next).inserted { continue }
        if match(next) { return next }
        pending.append(contentsOf: children(next).reversed())
    }
    return nil
}

func menu(_ root: AXUIElement, _ group: String, _ match: (String) -> Bool) -> AXUIElement? {
    guard let bar = element(value(root, "AXMenuBar")),
          let section = children(bar).first(where: { string($0, "AXTitle") == group }) else { return nil }
    return walk(children(section)) { node in
        string(node, "AXRole") == "AXMenuItem" && string(node, "AXTitle").map(match) == true
    }
}

func press(_ element: AXUIElement) -> Bool {
    AXUIElementPerformAction(element, kAXPressAction as CFString) == .success
}

/// The text field of a note. Before macOS 27 it has the same name for every note.
func isNoteField(_ node: AXUIElement) -> Bool {
    let id = string(node, "AXIdentifier") ?? ""
    return id.hasPrefix("Note[id=") || id == "Note Body Text View"
}

func shoppingField(_ root: AXUIElement) -> AXUIElement? {
    walk(children(root, "AXWindows")) {
        guard string($0, "AXRole") == "AXTextArea",
              isNoteField($0),
              let text = string($0, "AXValue") else { return false }
        return text.trimmingCharacters(in: .newlines) == "cereb shopping\nmilk\napples"
            || text.trimmingCharacters(in: .newlines) == "cereb shopping\nmilk\napples\npears\nbread"
    }
}

/// What Notes says about each item, without the note's text. The words come in
/// the language of the app, so the check shows what else tells a tick.
func describeItems(_ root: AXUIElement) -> Bool {
    guard let editor = shoppingField(root), let text = string(editor, "AXValue") else { return false }
    var range = CFRange(location: 0, length: text.utf16.count)
    guard let boxed = AXValueCreate(.cfRange, &range) else { return false }
    var answer: CFTypeRef?
    guard AXUIElementCopyParameterizedAttributeValue(editor, "AXAttributedStringForRange" as CFString, boxed, &answer) == .success,
          let attributes = answer as? NSAttributedString else { return false }
    var items: [String] = []
    attributes.enumerateAttributes(in: NSRange(location: 0, length: attributes.length)) { dict, _, _ in
        guard let prefix = dict[NSAttributedString.Key("AXListItemPrefix")] else { return }
        var item = "prefix \(prefix)"
        if let attachment = dict[NSAttributedString.Key("AXAttachment")], let button = element(attachment as CFTypeRef) {
            for key in ["AXRole", "AXSubrole", "AXIdentifier", "AXValue", "AXTitle", "AXDescription", "AXHelp", "AXSelected"] {
                if let answer = value(button, key) { item += ", \(key) \(answer)" }
            }
        }
        items.append(item.replacingOccurrences(of: "\n", with: " "))
    }
    print(items.isEmpty ? "no list items" : items.joined(separator: " | "))
    return !items.isEmpty
}

func tick(_ root: AXUIElement) -> Bool {
    guard let editor = shoppingField(root), let text = string(editor, "AXValue") else { return false }
    var range = CFRange(location: 0, length: text.utf16.count)
    guard let boxed = AXValueCreate(.cfRange, &range) else { return false }
    var answer: CFTypeRef?
    guard AXUIElementCopyParameterizedAttributeValue(editor, "AXAttributedStringForRange" as CFString, boxed, &answer) == .success,
          let attributes = answer as? NSAttributedString else { return false }
    var unchecked: AXUIElement?
    attributes.enumerateAttributes(in: NSRange(location: 0, length: attributes.length)) { dict, _, stop in
        if dict[NSAttributedString.Key("AXListItemPrefix")] as? String == "checklist item, incomplete",
           let attachment = dict[NSAttributedString.Key("AXAttachment")],
           let button = element(attachment as CFTypeRef), string(button, "AXRole") == "AXButton" {
            unchecked = button
            stop.pointee = true
        }
    }
    guard let button = unchecked else { return false }
    return press(button)
}

func prepare(_ app: NSRunningApplication, _ root: AXUIElement) -> Bool {
    guard until(2, { shoppingField(root) != nil }), app.activate(options: []),
          until(2, frontIsNotes), let editor = shoppingField(root) else { return false }
    var range = CFRange(location: "cereb shopping\n".utf16.count, length: "milk\napples".utf16.count)
    guard let selection = AXValueCreate(.cfRange, &range),
          AXUIElementSetAttributeValue(editor, "AXFocused" as CFString, kCFBooleanTrue) == .success,
          AXUIElementSetAttributeValue(editor, "AXSelectedTextRange" as CFString, selection) == .success,
          let checklist = menu(root, "Format", { $0 == "Checklist" }), press(checklist) else { return false }
    RunLoop.current.run(until: Date().addingTimeInterval(0.25))
    _ = tick(root)
    return true
}

func key(_ code: CGKeyCode, _ flags: CGEventFlags, _ pid: pid_t) {
    guard frontIsNotes() else { return }
    for down in [true, false] {
        let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
        event?.flags = flags
        event?.postToPid(pid)
    }
}

func attachPicture(_ app: NSRunningApplication, _ root: AXUIElement, _ path: String) -> Bool {
    func fixture() -> Bool {
        walk(children(root, "AXWindows")) {
            guard isNoteField($0),
                  let text = string($0, "AXValue") else { return false }
            return text.hasPrefix("cereb formats\n") && text.contains("bold-token") && text.contains("remove-this")
        } != nil
    }
    guard until(2, fixture), app.activate(options: []), until(2, frontIsNotes), fixture(),
          let attach = menu(root, "File", { $0.hasPrefix("Attach File") }),
          let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR4nGNQa32MFTEMLQkAscJjgXEJm8EAAAAASUVORK5CYII=") else { return false }
    let url = URL(fileURLWithPath: path)
    guard url.lastPathComponent == "cereb-notes-picture.png", tryOrFalse({ try png.write(to: url, options: .withoutOverwriting) }),
          press(attach) else { return false }
    func picker() -> AXUIElement? {
        walk(children(root, "AXWindows")) { node in
            string(node, "AXRole") == "AXSheet" || string(node, "AXSubrole") == "AXDialog"
        }
    }
    guard until(2, { picker() != nil }) else { return false }
    var completed = false
    defer { if !completed, picker() != nil { key(53, [], app.processIdentifier) } }
    key(5, [.maskCommand, .maskShift], app.processIdentifier)
    var input: AXUIElement?
    guard until(2, {
        input = picker().flatMap { pane in walk(children(pane)) { string($0, "AXRole") == "AXTextField" && (value($0, "AXFocused") as? Bool == true) } }
        return input != nil
    }), let input,
          AXUIElementSetAttributeValue(input, "AXValue" as CFString, path as CFString) == .success,
          string(input, "AXValue") == path else { return false }
    key(36, [], app.processIdentifier)
    guard until(2, {
        guard let pane = picker() else { return false }
        return walk(children(pane)) { node in
            let selected = value(node, "AXSelected") as? Bool == true
            return selected && walk([node], { string($0, "AXValue") == url.lastPathComponent || string($0, "AXTitle") == url.lastPathComponent }) != nil
        } != nil
    }), let pane = picker(), let open = walk(children(pane), { node in
        string(node, "AXRole") == "AXButton" && ["Open", "Attach", "Insert"].contains(string(node, "AXTitle") ?? "")
    }), press(open) else { return false }
    completed = until(2, { picker() == nil })
    return completed
}

func tryOrFalse(_ work: () throws -> Void) -> Bool {
    do { try work(); return true } catch { return false }
}

func mark(_ path: String) {
    FileManager.default.createFile(atPath: path, contents: Data())
}

func trashRow(_ root: AXUIElement, _ language: String) -> Bool {
    let name = language == "de" ? "Zuletzt gelöscht" : "Recently Deleted"
    guard let label = walk(children(root, "AXWindows"), { node in
        ["AXTitle", "AXValue", "AXDescription"].contains(where: { string(node, $0) == name })
    }) else { return false }
    var item = label
    for _ in 0..<8 {
        if string(item, "AXRole") == "AXRow" { break }
        guard let parent = element(value(item, "AXParent")) else { break }
        item = parent
    }
    let identifier = string(item, "AXRole") == "AXRow" ? string(item, "AXIdentifier") : nil
    let safe = identifier.flatMap { id in
        id.utf8.count <= 200 && id.rangeOfCharacter(from: .newlines) == nil ? id : nil
    }
    print("name \(name); AXRow identifier \(safe ?? "absent")")
    return true
}

func run() -> Int32 {
    let args = CommandLine.arguments
    guard ProcessInfo.processInfo.environment["CK_DESK_PROBE_APPROVED"] == "1",
          AXIsProcessTrusted(), args.count >= 2 else { return 2 }
    if args[1] == "watch", args.count == 4 {
        let workspace = NSWorkspace.shared
        let observer = workspace.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { notice in
            if (notice.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.bundleIdentifier == bundle {
                mark(args[3])
            }
        }
        defer { workspace.notificationCenter.removeObserver(observer) }
        if workspace.frontmostApplication == nil { return 1 }
        if frontIsNotes() { mark(args[3]) }
        mark(args[2])
        while true {
            if frontIsNotes() { mark(args[3]) }
            RunLoop.current.run(until: Date().addingTimeInterval(0.02))
        }
    }
    if args[1] == "finder", args.count == 2 {
        guard let finder = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.finder").first,
              finder.activate(options: []), until(2, { NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.finder" }) else { return 1 }
        return 0
    }
    guard args.count >= 3, let pid = Int32(args[2]), let app = NSRunningApplication(processIdentifier: pid),
          app.bundleIdentifier == bundle else { return 2 }
    let root = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(root, 0.3)
    switch args[1] {
    case "checklist": return prepare(app, root) ? 0 : 1
    case "attach-picture":
        guard args.count == 4 else { return 2 }
        return attachPicture(app, root, args[3]) ? 0 : 1
    case "shape":
        // Roles and identifiers only, for a version of Notes that is built differently.
        var seen = 0
        _ = walk(children(root, "AXWindows")) { node in
            seen += 1
            let id = string(node, "AXIdentifier") ?? ""
            let role = string(node, "AXRole") ?? "?"
            if role == "AXWindow" || role == "AXTextArea" || role == "AXWebArea" || role == "AXSheet" || id.hasPrefix("Note") {
                print("\(role)/\(string(node, "AXSubrole") ?? "-") id=\(id.prefix(80)) units=\(string(node, "AXValue")?.utf16.count ?? -1)")
            }
            return false
        }
        print("\(seen) elements; focused window \(value(root, "AXFocusedWindow") != nil)")
        return 0
    case "items": return until(1, { shoppingField(root) != nil }) && describeItems(root) ? 0 : 1
    case "tick-background": return !frontIsNotes() && until(1, { shoppingField(root) != nil }) && tick(root) ? 0 : 1
    case "hide": return !frontIsNotes() && app.hide() && until(2, { app.isHidden }) ? 0 : 1
    case "close-windows":
        guard !frontIsNotes() else { return 1 }
        let windows = children(root, "AXWindows")
        for window in windows {
            guard let button = element(value(window, "AXCloseButton")), press(button) else { return 1 }
        }
        return until(2, { children(root, "AXWindows").isEmpty }) ? 0 : 1
    case "undo-disabled":
        guard !frontIsNotes(), let undo = menu(root, "Edit", { $0.hasPrefix("Undo") }),
              value(undo, "AXEnabled") as? Bool == false else { return 1 }
        return 0
    case "trash-row":
        guard args.count == 4 else { return 2 }
        return trashRow(root, args[3]) ? 0 : 1
    default: return 2
    }
}

exit(run())
