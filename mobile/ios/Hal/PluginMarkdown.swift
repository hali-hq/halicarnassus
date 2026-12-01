import SwiftUI

/// Markdown in a plugin view (`UiKind.Markdown`), drawn by the
/// conversation's `MarkdownView` (folds, tables, pictures and all). Its
/// links: web pages through the Mac (its plugin's panel, else the browser),
/// action links to the plugin, nothing else leaves the app. Code blocks in
/// it stay code: no plugin views inside a plugin's view.
struct PluginMarkdown: View {
    let blocks: [MdBlock]
    /// The Mac its pictures come from (panels outside a thread have none
    /// in the environment).
    let machine: Machine
    let onAction: (String) -> Void
    /// A web page: its Mac plugin's panel, else the browser.
    let onLink: (URL) -> Void

    var body: some View {
        MarkdownView(blocks: blocks, spacing: 8)
            .environment(\.fenceHost, nil)
            .environment(\.halMachine, machine)
            .environment(
                \.openURL,
                OpenURLAction { url in
                    if let action = MarkdownLink.action(url) {
                        onAction(action)
                        return .handled
                    }
                    if MarkdownLink.web(url.absoluteString) != nil {
                        onLink(url)
                        return .handled
                    }
                    // Nothing else a plugin writes leaves the app.
                    return .discarded
                })
    }
}
