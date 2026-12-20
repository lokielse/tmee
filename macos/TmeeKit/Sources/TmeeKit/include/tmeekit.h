// C ABI between Rust (tmee-capture) and the TmeeKit Swift static library.
// Single source of truth: crates/tmee-capture/src/macos/ffi.rs mirrors this file.
#ifndef TMEEKIT_H
#define TMEEKIT_H

#include <stdint.h>

// Returns the ABI version of the linked TmeeKit (currently 1).
uint32_t tmee_kit_abi_version(void);

#endif
