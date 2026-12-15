// Calls Qt Quick Test's runner for the QML tests (`src/lib.rs`). Header-only: cxx compiles it
// into the bridge's C++.
#pragma once

#include <QtQuickTest/quicktest.h>

#include "my-drive-qml-tests/setup.h"

#include <string>
#include <vector>

#include "rust/cxx.h"

// Runs every `tst_*.qml` in `source_dir`, each engine prepared by `QuickTestSetup`; `arguments`
// is the command line, program name first. Returns Qt Quick Test's exit status: 0 when every
// test passed.
inline int run_quick_tests(rust::Slice<const rust::String> arguments, rust::Str name,
                           rust::Str source_dir)
{
    std::vector<std::string> storage;
    storage.reserve(arguments.size());
    for (const rust::String &argument : arguments) {
        storage.emplace_back(argument.data(), argument.size());
    }
    std::vector<char *> argv;
    argv.reserve(storage.size() + 1);
    for (std::string &argument : storage) {
        argv.push_back(argument.data());
    }
    argv.push_back(nullptr);
    const std::string test_name(name.data(), name.size());
    const std::string directory(source_dir.data(), source_dir.size());
    QuickTestSetup setup(QString::fromStdString(directory));
    return quick_test_main_with_setup(static_cast<int>(storage.size()), argv.data(),
                                      test_name.c_str(), directory.c_str(), &setup);
}
