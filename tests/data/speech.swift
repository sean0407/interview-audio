// Which languages this Mac can write down already, one a line. It downloads
// nothing and listens to nothing.
import Foundation
import Speech

@main struct Probe {
    static func main() async {
        guard SpeechTranscriber.isAvailable else { return }
        let there = await SpeechTranscriber.installedLocales.map { $0.identifier(.bcp47) }
        for id in ["zh-TW", "en-US"] {
            if let l = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: id)), there.contains(l.identifier(.bcp47)) {
                print(id)
            }
        }
    }
}
