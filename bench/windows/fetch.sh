#!/usr/bin/env bash
# fetch.sh WHAT...: into fetched/, checked and unpacked. The hashes are the ones
# GitHub shows for these files.
set -euo pipefail
releases=https://github.com/k2-fsa/sherpa-onnx/releases/download
mkdir -p fetched && cd fetched
fetch() {
  curl -fsSL --retry 3 -o "$2.tar.bz2" "$releases/$1/$2.tar.bz2"
  echo "$3 *$2.tar.bz2" | sha256sum -c
  tar xjf "$2.tar.bz2"
}
for what in "$@"; do
  case $what in
    library) fetch v2.0.4 sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib 895a0160132486804490370626028fc97eac9c2fa3fcf6284b838ebbe4d15050
      sha256sum sherpa-onnx-*-shared-*/lib/* ;;
    x-asr) fetch asr-models sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05 fa5f63d618e5a01526e275a358bb7772e403f84808a4769fba52cffd8160bf74 ;;
    qwen) fetch asr-models sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25 393f8a14e2f5fb96746aaab342997a40641001fbd5bf9592a080a8329178ee96 ;;
    kokoro) fetch tts-models kokoro-multi-lang-v1_1 6875844c082121da6e448dcb1e7f22f579042589e48611907a7d4913e88bed62 ;;
    *) echo "what is $what?" >&2; exit 1 ;;
  esac
done
