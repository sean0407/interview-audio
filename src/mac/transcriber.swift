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
// It ends when its input does, or the program that started it; also if the model
// is stuck then.

import AVFoundation
import Foundation
import Speech

let lock = NSLock()
/// Lines written and pieces of sound taken by the model: it isn't stuck while
/// this goes up. Under `lock`.
nonisolated(unsafe) var moves = 0

func emit(_ parts: String...) {
    // A text is one line, whatever is in it.
    let line = parts.map { $0.split(omittingEmptySubsequences: false, whereSeparator: { $0.isNewline || $0 == "\t" }).joined(separator: " ") }
    lock.withLock {
        moves += 1
        FileHandle.standardOutput.write(Data((line.joined(separator: "\t") + "\n").utf8))
    }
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

/// Sound on its way to the model. Once 10 seconds wait, nothing more is read:
/// the rest waits in the program that started this one, which then knows when
/// the model doesn't keep up.
final class Backlog: @unchecked Sendable {
    private let changed = NSCondition()
    private var waiting: [AnalyzerInput] = []
    private var asks: CheckedContinuation<AnalyzerInput?, Never>?
    private var over = false

    /// The model has to do something: sound can't get on, or no more comes.
    var presses: Bool {
        changed.lock()
        defer { changed.unlock() }
        return over || waiting.count >= most
    }

    /// Pieces of 0.1 s.
    private let most = 100

    func put(_ piece: AnalyzerInput) {
        changed.lock()
        while waiting.count >= most { changed.wait() }
        let asked = asks
        asks = nil
        if asked == nil { waiting.append(piece) }
        changed.unlock()
        asked?.resume(returning: piece)
    }

    func finish() {
        changed.lock()
        over = true
        let asked = asks
        asks = nil
        changed.unlock()
        asked?.resume(returning: nil)
    }

    /// For one that asks at a time. Nil at the end.
    func next() async -> AnalyzerInput? {
        lock.withLock { moves += 1 }
        return await withCheckedContinuation { asked in
            changed.lock()
            if waiting.isEmpty && !over {
                asks = asked
                changed.unlock()
                return
            }
            let piece = waiting.isEmpty ? nil : waiting.removeFirst()
            changed.signal()
            changed.unlock()
            asked.resume(returning: piece)
        }
    }
}

/// 48 kHz mono samples from standard input, as the model wants them.
final class Input: @unchecked Sendable {
    let from = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 1, interleaved: false)!
    let to: AVAudioFormat
    let converter: AVAudioConverter
    let sink: Backlog

    init(to: AVAudioFormat, sink: Backlog) throws {
        guard let c = AVAudioConverter(from: from, to: to) else { throw Failure(errorDescription: "cannot convert the sound") }
        c.primeMethod = .none
        (self.to, self.converter, self.sink) = (to, c, sink)
    }

    func run() {
        endIfStuck(sink)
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
                sink.put(AnalyzerInput(buffer: c))
            }
            if got < frames { break }
        }
        // The analyzer never finishes if it got nothing.
        if !any { exit(0) }
        sink.finish()
    }
}

/// Ends the program once the model has done nothing for 15 seconds although it
/// had to. One that works writes a line or takes sound many times a second then.
func endIfStuck(_ sink: Backlog) {
    Thread {
        var (last, idle) = (-1, 0)
        // Counted, not timed: a Mac that sleeps is no reason.
        while idle < 30 {
            Thread.sleep(forTimeInterval: 0.5)
            let now = lock.withLock { moves }
            idle = sink.presses && now == last ? idle + 1 : 0
            last = now
        }
        emit("error", "the model is stuck")
        exit(1)
    }.start()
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
    #if TESTING
        // For a test: a model that is stuck, on a Mac that needn't have one.
        if wanted == "stuck" {
            emit("ready")
            let pcm = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true)!
            try Input(to: pcm, sink: Backlog()).run()
            try await Task.sleep(for: .seconds(3600))
        }
    #endif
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
    let sink = Backlog()
    let stream = AsyncStream { await sink.next() }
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
