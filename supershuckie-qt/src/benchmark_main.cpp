#include <array>
#include <charconv>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <optional>
#include <string>
#include <string_view>

#include "supershuckie/frontend.h"

namespace {
constexpr std::uint64_t DEFAULT_FRAMES = 10000;

struct BenchmarkOptions {
    std::string rom_path;
    std::optional<std::string> replay_path;
    std::optional<std::string> save_state_path;
    std::string output_path = "benchmark-results.json";
    std::uint64_t frames = DEFAULT_FRAMES;
    std::size_t repeat = 1;
    bool nds_jit = false;
};

void print_usage(FILE *stream, const char *argv0) {
    std::fprintf(
        stream,
        "Usage: %s --rom <path> [--replay <path> | --save-state <path>] [--frames <count>] [--repeat <count>] [--output <path>] [--nds-jit]\n",
        argv0
    );
}

bool parse_u64(std::string_view value, std::uint64_t &out) {
    const char *begin = value.data();
    const char *end = value.data() + value.size();
    auto result = std::from_chars(begin, end, out);
    return result.ec == std::errc() && result.ptr == end;
}

bool expect_value(int argc, char **argv, int &index, const char *flag, std::string &into) {
    if(index + 1 >= argc) {
        std::fprintf(stderr, "Missing value for %s\n", flag);
        return false;
    }

    into = argv[++index];
    return true;
}

bool parse_args(int argc, char **argv, BenchmarkOptions &options) {
    for(int i = 1; i < argc; i++) {
        const std::string_view arg = argv[i];

        if(arg == "--help" || arg == "-h") {
            print_usage(stdout, argv[0]);
            return false;
        }
        if(arg == "--rom") {
            if(!expect_value(argc, argv, i, "--rom", options.rom_path)) {
                return false;
            }
            continue;
        }
        if(arg == "--replay") {
            std::string path;
            if(!expect_value(argc, argv, i, "--replay", path)) {
                return false;
            }
            options.replay_path = std::move(path);
            continue;
        }
        if(arg == "--save-state") {
            std::string path;
            if(!expect_value(argc, argv, i, "--save-state", path)) {
                return false;
            }
            options.save_state_path = std::move(path);
            continue;
        }
        if(arg == "--output") {
            if(!expect_value(argc, argv, i, "--output", options.output_path)) {
                return false;
            }
            continue;
        }
        if(arg == "--frames") {
            std::string value;
            if(!expect_value(argc, argv, i, "--frames", value)) {
                return false;
            }
            if(!parse_u64(value, options.frames) || options.frames == 0) {
                std::fprintf(stderr, "Invalid frame count: %s\n", value.c_str());
                return false;
            }
            continue;
        }
        if(arg == "--repeat") {
            std::string value;
            std::uint64_t parsed = 0;
            if(!expect_value(argc, argv, i, "--repeat", value)) {
                return false;
            }
            if(!parse_u64(value, parsed) || parsed == 0) {
                std::fprintf(stderr, "Invalid repeat count: %s\n", value.c_str());
                return false;
            }
            options.repeat = static_cast<std::size_t>(parsed);
            continue;
        }
        if(arg == "--nds-jit") {
            options.nds_jit = true;
            continue;
        }

        std::fprintf(stderr, "Unknown argument: %.*s\n", static_cast<int>(arg.size()), arg.data());
        return false;
    }

    if(options.rom_path.empty()) {
        std::fprintf(stderr, "A ROM path is required.\n");
        return false;
    }

    if(options.replay_path.has_value() && options.save_state_path.has_value()) {
        std::fprintf(stderr, "Use either --replay or --save-state, not both.\n");
        return false;
    }

    return true;
}

bool asked_for_help(int argc, char **argv) {
    for(int i = 1; i < argc; i++) {
        const std::string_view arg = argv[i];
        if(arg == "--help" || arg == "-h") {
            return true;
        }
    }
    return false;
}
}

int main(int argc, char **argv) {
    BenchmarkOptions options;
    if(!parse_args(argc, argv, options)) {
        if(asked_for_help(argc, argv)) {
            return 0;
        }
        print_usage(stderr, argv[0]);
        return 1;
    }

    std::array<char, 4096> error{};
    const char *replay_path = options.replay_path ? options.replay_path->c_str() : nullptr;
    const char *save_state_path = options.save_state_path ? options.save_state_path->c_str() : nullptr;

    if(!supershuckie_run_benchmark(
        options.rom_path.c_str(),
        replay_path,
        save_state_path,
        options.output_path.c_str(),
        options.frames,
        options.repeat,
        options.nds_jit,
        error.data(),
        error.size()
    )) {
        std::fprintf(stderr, "Benchmark failed: %s\n", error.data()[0] != '\0' ? error.data() : "unknown error");
        return 1;
    }

    std::printf("Benchmark report written to %s\n", options.output_path.c_str());
    return 0;
}
