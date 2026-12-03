import AppKit
import SwiftTerm
import SwiftUI

/// An LLM agent (`/agent`: Claude Code, Codex, ...) running in a terminal in the side dock. The
/// engine prepares it and serves it the world's tools; this runs its program and says when it
/// ends.
final class AgentPane: NSObject, ObservableObject, LocalProcessTerminalViewDelegate {
    let name: String
    let token: String
    let view: LocalProcessTerminalView
    @Published private(set) var exited = false
    @Published private(set) var exitMessage = ""
    /// Called once, when the program ends or can't start (with why).
    private var onEnd: ((String?) -> Void)?
    private var pendingInit: DispatchWorkItem?

    /// `start` is the engine's agent_start: program, args, dir, env, name and token.
    init(start: JSON, font: NSFont, onEnd: @escaping (String?) -> Void) {
        name = start["name"].string
        token = start["token"].string
        self.onEnd = onEnd
        view = LocalProcessTerminalView(frame: NSRect(x: 0, y: 0, width: 360, height: 400))
        super.init()
        view.font = font.isFixedPitch ? font : NSFont.monospacedSystemFont(ofSize: font.pointSize, weight: .regular)
        view.processDelegate = self
        view.startProcess(
            executable: start["program"].string,
            args: start["args"].array.map(\.string),
            environment: Self.environment(adding: start["env"]),
            currentDirectory: start["dir"].string
        )
        if let initialInput = start["initial_input"].optionalString, !initialInput.isEmpty {
            let delayMs = max(0, start["initial_input_delay_ms"].optionalInt ?? 1500)
            let work = DispatchWorkItem { [weak self] in
                guard let self, !self.exited else { return }
                self.view.send(txt: initialInput + "\r")
            }
            pendingInit = work
            DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(delayMs), execute: work)
        }
    }

    /// The app's environment, with the agent's variables and what a terminal program expects.
    /// (SwiftTerm passes only what it's given.)
    private static func environment(adding extra: JSON) -> [String] {
        var env = ProcessInfo.processInfo.environment
        env["TERM"] = "xterm-256color"
        env["COLORTERM"] = "truecolor"
        // Apps opened from the Finder have no locale variables, and agents print UTF-8.
        if env["LANG"] == nil && env["LC_ALL"] == nil && env["LC_CTYPE"] == nil { env["LANG"] = "en_US.UTF-8" }
        for (key, value) in extra.object { env[key] = value.string }
        return env.map { "\($0.key)=\($0.value)" }
    }

    func focus() {
        // Once it's in a window: a new pane isn't yet.
        DispatchQueue.main.async { [weak self] in
            guard let view = self?.view else { return }
            view.window?.makeFirstResponder(view)
        }
    }

    /// Stops the program, without calling `onEnd`.
    func stop() {
        pendingInit?.cancel()
        pendingInit = nil
        onEnd = nil
        view.terminate()
    }

    private func ended(_ error: String?, exitCode: Int32? = nil) {
        pendingInit?.cancel()
        pendingInit = nil
        exited = true
        if let error {
            exitMessage = "\(name) failed: \(error)"
        } else if let code = exitCode, code != 0 {
            exitMessage = "\(name) exited (status \(code))"
        } else {
            exitMessage = "\(name) exited"
        }
        view.feed(text: "\r\n\u{1b}[2m[\(exitMessage) — click Close or run /agent stop to dismiss]\u{1b}[0m\r\n")
        let onEnd = self.onEnd
        self.onEnd = nil
        onEnd?(error)
    }

    // MARK: LocalProcessTerminalViewDelegate (on the main queue)

    func processTerminated(source: TerminalView, exitCode: Int32?) { ended(nil, exitCode: exitCode) }
    func processFailedToStart(source: TerminalView, error: LocalProcessError) { ended("\(error)") }
    func sizeChanged(source: LocalProcessTerminalView, newCols: Int, newRows: Int) {}
    func setTerminalTitle(source: LocalProcessTerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
}

/// The agent's terminal in the side dock, with a dismiss bar once the process has exited.
struct AgentPaneView: View {
    @ObservedObject var pane: AgentPane
    var onClose: () -> Void = {}

    var body: some View {
        VStack(spacing: 0) {
            if pane.exited {
                HStack {
                    Text(pane.exitMessage)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer()
                    Button("Close", action: onClose)
                        .buttonStyle(.borderless)
                        .controlSize(.small)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(.bar)
                Divider()
            }
            AgentTerminalRepresentable(pane: pane)
        }
    }
}

private struct AgentTerminalRepresentable: NSViewRepresentable {
    let pane: AgentPane

    func makeNSView(context: Context) -> LocalProcessTerminalView { pane.view }
    func updateNSView(_ view: LocalProcessTerminalView, context: Context) {}
}
