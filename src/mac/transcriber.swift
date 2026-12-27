// Speech to text on this Mac: Apple's SpeechAnalyzer only has a Swift
// interface, so it runs as a small program of its own.
//
// From OpenIV (MIT OR Apache-2.0), which derives from rec-rs. The sound goes to
// the model exactly as there, so that the same words come out.
//
//   interview-transcriber LOCALE
//
// Standard input: mono 32-bit float samples at 48 kHz, until it is closed.
// Standard output: a line for each of these, its parts separated by tabs:
//   downloading         the language is being fetched from Apple; again every
//                       few seconds
//   ready               listening
//   partial A B TEXT    text that may still change, from second A to B
//   final A B TEXT      text that won't
//   nomodel             there is none for this language, and it ends
//   error TEXT          why it ends
//
// It ends when its input does, or the program that started it.

import AVFoundation
import Foundation
import Speech

let lock = NSLock()

func emit(_ parts: String...) {
    // A text is one line, whatever is in it.
    let line = parts.map { $0.split(omittingEmptySubsequences: false, whereSeparator: { $0.isNewline || $0 == "\t" }).joined(separator: " ") }
    lock.withLock { FileHandle.standardOutput.write(Data((line.joined(separator: "\t") + "\n").utf8)) }
}

struct Failure: LocalizedError {
    let errorDescription: String?
}

struct NoModel: Error {}

/// Reads until `count` bytes are there; fewer at the end of the input.
func readFully(_ p: UnsafeMutableRawPointer, _ count: Int) -> Int {
    var got = 0
    while got < count {
        let n = read(0, p + got, count - got)
        if n < 0 && errno == EINTR { continue }
        if n <= 0 { break }
        got += n
    }
    return got
}

/// 48 kHz mono samples from standard input, as the model wants them.
final class Input: @unchecked Sendable {
    let from = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 1, interleaved: false)!
    let to: AVAudioFormat
    let converter: AVAudioConverter
    let sink: AsyncStream<AnalyzerInput>.Continuation

    init(to: AVAudioFormat, sink: AsyncStream<AnalyzerInput>.Continuation) throws {
        guard let c = AVAudioConverter(from: from, to: to) else { throw Failure(errorDescription: "cannot convert the sound") }
        c.primeMethod = .none
        (self.to, self.converter, self.sink) = (to, c, sink)
    }

    func run() {
        let frames = 4800  // 0.1 s
        var any = false
        while true {
            guard let b = AVAudioPCMBuffer(pcmFormat: from, frameCapacity: AVAudioFrameCount(frames)) else { break }
            let got = readFully(b.floatChannelData![0], frames * 4) / 4
            if got == 0 { break }
            b.frameLength = AVAudioFrameCount(got)
            let room = AVAudioFrameCount(Double(got) * to.sampleRate / from.sampleRate) + 32
            guard let c = AVAudioPCMBuffer(pcmFormat: to, frameCapacity: room) else { break }
            var given = false
            var error: NSError?
            converter.convert(to: c, error: &error) { _, status in
                if given {
                    status.pointee = .noDataNow
                    return nil
                }
                given = true
                status.pointee = .haveData
                return b
            }
            if let error {
                emit("error", error.localizedDescription)
                exit(1)
            }
            if c.frameLength > 0 {
                any = true
                sink.yield(AnalyzerInput(buffer: c))
            }
            if got < frames { break }
        }
        // The analyzer never finishes if it got nothing.
        if !any { exit(0) }
        sink.finish()
    }
}

/// Fetches what the language needs, if it isn't here.
func fetch(_ transcriber: SpeechTranscriber) async throws {
    guard let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) else { return }
    let telling = Task {
        while !Task.isCancelled {
            emit("downloading")
            try? await Task.sleep(for: .seconds(4))
        }
    }
    defer { telling.cancel() }
    try await request.downloadAndInstall()
}

func run() async throws {
    let wanted = CommandLine.arguments.dropFirst().first ?? "zh-TW"
    guard SpeechTranscriber.isAvailable, let locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: wanted)) else {
        throw NoModel()
    }
    let transcriber = SpeechTranscriber(
        locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults, .fastResults], attributeOptions: [])
    do {
        try await fetch(transcriber)
    } catch {
        // No network, no room for it, or Apple has none.
        FileHandle.standardError.write(Data("\(error)\n".utf8))
        throw NoModel()
    }
    guard let pcm = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) else { throw NoModel() }
    let analyzer = SpeechAnalyzer(modules: [transcriber])
    let (stream, sink) = AsyncStream<AnalyzerInput>.makeStream()
    let results = Task {
        do {
            for try await r in transcriber.results {
                emit(r.isFinal ? "final" : "partial", "\(r.range.start.seconds)", "\(r.range.end.seconds)", String(r.text.characters))
            }
        } catch {
            // At once: the input may go on for an hour.
            emit("error", error.localizedDescription)
            exit(1)
        }
    }
    try await analyzer.start(inputSequence: stream)
    let input = try Input(to: pcm, sink: sink)
    emit("ready")
    // Blocking reads: a thread of its own.
    await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
        Thread {
            input.run()
            done.resume()
        }.start()
    }
    try await analyzer.finalizeAndFinishThroughEndOfInput()
    await results.value
}

/// Ends with the program that started this one, also while a model is loading
/// or if something else holds the other end of the input open.
func endWithParent() -> DispatchSourceProcess {
    let parent = getppid()
    let gone = DispatchSource.makeProcessSource(identifier: parent, eventMask: .exit, queue: .global())
    gone.setEventHandler { _exit(0) }
    gone.resume()
    // It was gone before that.
    if parent == 1 || getppid() != parent { _exit(0) }
    return gone
}

@main struct Transcriber {
    static func main() async {
        // The app went away: end quietly instead of raising an exception.
        signal(SIGPIPE, SIG_DFL)
        let parent = endWithParent()
        do {
            try await run()
        } catch is NoModel {
            emit("nomodel")
            exit(1)
        } catch {
            emit("error", error.localizedDescription)
            exit(1)
        }
        withExtendedLifetime(parent) {}
    }
}
