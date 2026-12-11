// Turns a message's text into styled, tappable text: inline Markdown plus bare links.

import Foundation

enum MessageText {
    private static let markdown = AttributedString.MarkdownParsingOptions(
        interpretedSyntax: .inlineOnlyPreservingWhitespace,
        failurePolicy: .returnPartiallyParsedIfPossible
    )
    private static let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue)

    /// Bold, italic, code and `[links](…)` are rendered like desktop Brumm; `www.`, `https://` and
    /// e-mail addresses written out in the text become links too. Images are never fetched.
    static func attributed(_ text: String) -> AttributedString {
        var styled = (try? AttributedString(markdown: text, options: markdown)) ?? AttributedString(text)
        guard let detector else { return styled }
        let plain = String(styled.characters)
        for match in detector.matches(in: plain, range: NSRange(plain.startIndex..., in: plain)) {
            guard let url = match.url,
                  let found = Range(match.range, in: plain),
                  let range = Range(found, in: styled),
                  styled[range].link == nil else { continue }
            styled[range].link = url
        }
        return styled
    }
}
