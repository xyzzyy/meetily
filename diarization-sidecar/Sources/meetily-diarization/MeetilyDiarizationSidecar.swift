import Foundation
import FluidAudio

private enum SpeakerModel: String, Codable {
    case wespeaker, pyannote, nemotronInt8, nemotronFp16
}

private struct Request: Codable {
    let model: SpeakerModel?
    let action: String
    let meetingId: String?
    let modelCachePath: String
    let outputPath: String?
    let sources: [AudioSource]?
    let tuning: Tuning?
}

private struct Tuning: Codable {
    let clusteringThreshold: Double?
    let warmStartFa: Double?
    let warmStartFb: Double?
    let minSpeakers: Int?
    let maxSpeakers: Int?
    let numSpeakers: Int?
}

private struct AudioSource: Codable {
    let kind: String
    let path: String
    let forcedSpeakerId: String?
}

private struct Response: Codable {
    let ok: Bool
    let meetingId: String?
    let intervals: [Interval]
    let error: String?
}

@main
private enum MeetilyDiarizationSidecar {
    static func main() async { await run() }

    private static func run() async {
        do {
            guard #available(macOS 14.4, *) else {
                throw SidecarError.unsupportedMacOS
            }
            let request = try JSONDecoder().decode(
                Request.self,
                from: FileHandle.standardInput.readDataToEndOfFile()
            )
            let cache = URL(fileURLWithPath: request.modelCachePath, isDirectory: true)
            try FileManager.default.createDirectory(at: cache, withIntermediateDirectories: true)
            let analyze = try await analyzer(for: request, cache: cache)

            if request.action == "prepare" {
                try emit(Response(ok: true, meetingId: request.meetingId, intervals: [], error: nil))
                return
            }
            guard request.action == "process" else {
                throw SidecarError.invalidAction(request.action)
            }

            var intervals: [Interval] = []
            for source in request.sources ?? [] {
                do {
                    intervals.append(contentsOf: try await analyze(source))
                } catch OfflineDiarizationError.noSpeechDetected {
                    continue
                }
            }

            intervals = IntervalProcessing.prepare(intervals)
            let response = Response(
                ok: true,
                meetingId: request.meetingId,
                intervals: intervals,
                error: nil
            )
            let data = try encoded(response)
            if let path = request.outputPath {
                try data.write(to: URL(fileURLWithPath: path), options: .atomic)
            }
            emitData(data)
        } catch {
            let response = Response(
                ok: false,
                meetingId: nil,
                intervals: [],
                error: error.localizedDescription
            )
            try? emit(response)
            Foundation.exit(1)
        }
    }

    private static func analyzer(for request: Request, cache: URL) async throws -> (AudioSource) async throws -> [Interval] {
        let model = request.model ?? .wespeaker
        switch model {
        case .wespeaker, .pyannote:
            let config = try configuration(from: request.tuning, useCommunityDefaults: model == .pyannote)
            let manager = OfflineDiarizerManager(config: config)
            try await manager.prepareModels(directory: cache)
            return { source in
                let result = try await manager.process(URL(fileURLWithPath: source.path))
                return result.segments.map { segment in
                    Interval(
                        speakerId: source.forcedSpeakerId ?? "\(source.kind)-\(segment.speakerId)",
                        source: source.kind,
                        start: Double(segment.startTimeSeconds),
                        end: Double(segment.endTimeSeconds),
                        confidence: Double(segment.qualityScore),
                        isOverlap: false,
                        candidateSpeakerIds: []
                    )
                }
            }
        case .nemotronInt8, .nemotronFp16:
            let preset = model == .nemotronInt8 ? "c128-split-w8a8" : "fast128"
            guard let config = Nemotron3Config.preset(named: preset) else {
                throw SidecarError.invalidAction(preset)
            }
            let models = try await Nemotron3Models.loadFromHuggingFace(config: config, cacheDirectory: cache)
            let diarizer = Nemotron3Diarizer(config: config, models: models)
            return { source in
                let audio = try AudioConverter().resampleAudioFile(path: source.path)
                guard !audio.isEmpty else { return [] }
                // processComplete resets speaker state for each independent source.
                let (scores, frames) = try diarizer.processComplete(audio)
                return Nemotron3Diarizer.segments(probabilities: scores, frameCount: frames).map { segment in
                    let start = Int((segment.startSeconds * 100).rounded())
                    let end = min(frames, Int((segment.endSeconds * 100).rounded()))
                    let total = (start..<end).reduce(0.0) { sum, frame in
                        sum + Double(scores[frame * 8 + segment.speakerIndex])
                    }
                    return Interval(
                        speakerId: source.forcedSpeakerId ?? "\(source.kind)-\(segment.speakerIndex)",
                        source: source.kind,
                        start: Double(segment.startSeconds),
                        end: Double(segment.endSeconds),
                        confidence: total / Double(max(1, end - start)),
                        isOverlap: false,
                        candidateSpeakerIds: []
                    )
                }
            }
        }
    }

    private static func configuration(from tuning: Tuning?, useCommunityDefaults: Bool) throws -> OfflineDiarizerConfig {
        var config = OfflineDiarizerConfig()
        // Preserve Meetily's 0.90 cosine cut in the new Euclidean distance units.
        if let similarity = tuning?.clusteringThreshold ?? (useCommunityDefaults ? nil : 0.90) {
            config.clustering.threshold = sqrt(2 * (1 - similarity))
        }
        guard let tuning else {
            try config.validate()
            return config
        }
        if let value = tuning.warmStartFa { config.clustering.warmStartFa = value }
        if let value = tuning.warmStartFb { config.clustering.warmStartFb = value }
        if let value = tuning.minSpeakers { config.clustering.minSpeakers = value }
        if let value = tuning.maxSpeakers { config.clustering.maxSpeakers = value }
        if let value = tuning.numSpeakers { config.clustering.numSpeakers = value }
        try config.validate()
        return config
    }

    private static func encoded(_ response: Response) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return try encoder.encode(response)
    }

    private static func emitData(_ data: Data) {
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data([0x0A]))
    }

    private static func emit(_ response: Response) throws {
        emitData(try encoded(response))
    }
}

private enum SidecarError: LocalizedError {
    case unsupportedMacOS
    case invalidAction(String)

    var errorDescription: String? {
        switch self {
        case .unsupportedMacOS:
            return "Speaker refinement requires macOS 14.4 or newer"
        case .invalidAction(let action):
            return "Unsupported sidecar action: \(action)"
        }
    }
}
