# Serve read-only `.text` prologues and `.rodata` constants directly from the local ELF during
# stack unwinding and variable inspection instead of issuing remote SWD `$m` reads per frame.
set trust-readonly-sections on
set stack-cache on
set code-cache on

# Harmless no-op `from` user command preventing Python REPL debug-tracker extensions
# (e.g. OcpCadViewer) from emitting `Undefined command: "from". Try "help".` in GDB.
define from
end
