Stress tests
============

Big battles for seeing how fast the engine runs on your machine. Each one is
a script that sets up a fight, plus the map it plays on (in maps/). They need
Forged Alliance and FAF's code, the same as a normal game.

Run them from a terminal, in the folder you unpacked (the one holding this
stress-tests folder). Start with the program for your system:

    Windows:  .\rts-core-engine.exe
    macOS:    "./RTS Core Engine.app/Contents/MacOS/rts-core-engine"
    Linux:    ./rts-core-engine

then add the options for a test from below, all on one line. --no-audio is
optional: leave it out to hear the battle.


Watch it on screen
------------------
The status bar shows FPS, how long a frame took and what limits it (cpu, gpu
or vsync), and the sim's ms per tick. Close the window to stop.

Air: 63 armies of 1000 fighters each, one huge dogfight in the middle.

    --no-audio --vault stress-tests --no-ai --armies 0 --player 1 --map /maps/stress_63/stress_63_scenario.lua --script stress-tests/air.lua

Land: 63 armies of 1000 tanks and 10 experimentals each, all attacking the
middle.

    --no-audio --vault stress-tests --no-ai --armies 0 --player 1 --map /maps/stress_63/stress_63_scenario.lua --script stress-tests/land.lua

Air duel: two armies of 10,000 fighters on Seton's Clutch. You fly army 1.

    --no-audio --no-ai --armies 2 --player 1 --map /maps/SCMP_009/SCMP_009_scenario.lua --script stress-tests/air_duel.lua


Benchmark
---------
To measure rather than watch, run a test headless and get a summary (ms per
tick, the slowest ticks, which parts of the sim took the time):

    --bench land

The tests are air, land, air-duel and ai (an hour-long 4v4 of the built-in
AI, a few minutes to run); --bench all runs each in turn and prints a table. --ticks 100 makes a run shorter. Compare numbers only between
runs whose checksum line matches: those played the same battle.

Add --bench-graph bench.html for a page of graphs (open it in a browser):
the time each tick took, split by which part of the sim took it, the
number of units, projectiles and props, and how many CPU cores and how much
memory the game used, over the whole run.


Changing them
-------------
The scripts are plain Lua: the numbers at the top of each (units per army and
so on) can be edited. Your own maps and mods still load alongside these.
