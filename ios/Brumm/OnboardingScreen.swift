// First-run screen, laid out like desktop Brumm's onboarding: create, link or restore an identity.

import CoreImage.CIFilterBuiltins
import SwiftUI

struct OnboardingScreen: View {
    let store: ChatStore
    @State private var mode = Mode.create
    @State private var displayName = ""
    @State private var seedPhrase = ""
    @FocusState private var focused: Bool

    private static let formWidth: CGFloat = 380
    private static let titleSize: CGFloat = 38
    private static let topSpace: CGFloat = 20
    private static let fieldRadius: CGFloat = 8
    private static let seedLines = 6

    private enum Mode: CaseIterable {
        case create, link, restore

        var title: LocalizedStringKey {
            switch self {
            case .create: "I'm new"
            case .link: "Link device"
            case .restore: "Restore"
            }
        }
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 0) {
                Text("Brumm")
                    .font(.system(size: Self.titleSize, weight: .bold))
                    .foregroundStyle(BrummTheme.accent)
                    .padding(.top, Self.topSpace)
                Text("free · secure · decentral")
                    .foregroundStyle(BrummTheme.muted)
                    .padding(.top, 4)
                VStack(alignment: .leading, spacing: 12) {
                    tabs
                    switch mode {
                    case .create, .restore: identityForm
                    case .link: LinkPanel(store: store)
                    }
                }
                .frame(maxWidth: Self.formWidth)
                .padding(.top, 24)
            }
            .padding(.horizontal, 16)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .background(BrummTheme.background)
        .toolbar(.hidden, for: .navigationBar)
    }

    /// Three equal segments across the form, like the desktop tabs.
    private var tabs: some View {
        HStack(spacing: 8) {
            ForEach(Mode.allCases, id: \.self) { option in
                Button {
                    focused = false
                    mode = option
                } label: {
                    Text(option.title)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, minHeight: BrummTheme.touchTarget)
                        .background(mode == option ? BrummTheme.input : .clear,
                                    in: RoundedRectangle(cornerRadius: Self.fieldRadius))
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .foregroundStyle(mode == option ? .white : BrummTheme.muted)
                .accessibilityAddTraits(mode == option ? .isSelected : [])
            }
        }
    }

    private var identityForm: some View {
        let restore = mode == .restore
        let name = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        let ready = !name.isEmpty && (!restore || !seedPhrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        return VStack(alignment: .leading, spacing: 8) {
            Text("What should your contacts call you?")
            TextField("display name", text: $displayName)
                .textContentType(.nickname)
                .submitLabel(restore ? .next : .go)
                .focused($focused)
                .modifier(FieldStyle())
                .onSubmit { if ready && !restore { store.createIdentity(name: name) } }
            if restore {
                Text("Your 24-word seed phrase").padding(.top, 4)
                TextField("word1 word2 …", text: $seedPhrase, axis: .vertical)
                    .lineLimit(Self.seedLines, reservesSpace: true)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .modifier(FieldStyle())
                Text("Restoring starts fresh: contacts and chats are not recovered. To keep them, link from a device you still have.")
                    .font(.footnote)
                    .foregroundStyle(BrummTheme.muted)
            }
            Button {
                focused = false
                if restore { store.restoreIdentity(phrase: seedPhrase, name: name) }
                else { store.createIdentity(name: name) }
            } label: {
                Group {
                    if store.submittingIdentity { ProgressView().tint(.white) }
                    else { Text(restore ? "Restore identity" : "Let's go").fontWeight(.semibold) }
                }
                .frame(maxWidth: .infinity, minHeight: BrummTheme.touchTarget)
                .foregroundStyle(.white)
                .background(BrummTheme.primary, in: RoundedRectangle(cornerRadius: Self.fieldRadius))
            }
            .buttonStyle(.plain)
            .opacity(ready ? 1 : 0.45)
            .disabled(!ready || store.submittingIdentity)
            .padding(.top, 8)
        }
    }
}

private struct FieldStyle: ViewModifier {
    func body(content: Content) -> some View {
        content
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            .background(BrummTheme.input, in: RoundedRectangle(cornerRadius: 8))
    }
}

/// Asks the core for a link ticket as soon as it shows, then offers it as QR code, text and share sheet.
private struct LinkPanel: View {
    let store: ChatStore
    private static let qrSize: CGFloat = 220

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("On your other device, open “Devices” → “Link a new device” and paste this link or scan the code.")
            if let link = store.link {
                LinkCode(link: link)
                    .frame(width: Self.qrSize, height: Self.qrSize)
                    .frame(maxWidth: .infinity)
                Text(link)
                    .font(.footnote.monospaced())
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .modifier(FieldStyle())
                HStack(spacing: 8) {
                    Button("Copy link", systemImage: "document.on.document") { UIPasteboard.general.string = link }
                    Spacer()
                    ShareLink(item: link) { Label("Share", systemImage: "square.and.arrow.up") }
                }
                waiting("waiting for your other device…")
            } else {
                waiting("connecting to the brumm network…")
            }
        }
        .onAppear { if store.link == nil && !store.requestingLink { store.startLinking() } }
    }

    private func waiting(_ text: LocalizedStringKey) -> some View {
        HStack(spacing: 8) {
            ProgressView()
            Text(text).foregroundStyle(BrummTheme.muted)
        }
    }
}

private struct LinkCode: View {
    let link: String

    var body: some View {
        if let image = code {
            Image(uiImage: image)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .padding(10)
                .background(.white, in: RoundedRectangle(cornerRadius: 8))
                .accessibilityLabel("Device link QR code")
        }
    }

    private var code: UIImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(link.utf8)
        guard let output = filter.outputImage,
              let image = CIContext().createCGImage(output, from: output.extent) else { return nil }
        return UIImage(cgImage: image)
    }
}
