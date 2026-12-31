# Game boot checks

New Super Mario Bros. exposed two gaps in the direct-boot BIOS. ARM7 called
WaitByLoop during startup and later called GetCRC16. The emulator now keeps
the first wait on the emulated clock and computes the checksum over the
supplied halfwords. Both CPUs reached game code 30 frames into a headless
run. The display stayed blank.

The IRQ path calls the program's handler through the BIOS convention and
restores the interrupted registers on return. IPCSYNC and FIFO events can
raise interrupts on the other CPU. The automated tests use synthetic programs.

Save-state format EZDS04 records each CPU's BIOS wait deadline. EZDS03 states
can still be loaded and start with both deadlines clear.

The ARM7 SPI bus now exposes default firmware settings and power registers.
Direct boot copies the same settings to RAM and sets the post-boot flag.
The firmware image is synthesized from documented fields. A 60-frame
New Super Mario Bros. check still showed a blank display.

EZDS05 records the active SPI transaction and power registers. EZDS03 and
EZDS04 states still load with the SPI bus in its default state.

ARM9 now handles more of the instruction set used by DS software. This
includes ARM and Thumb interworking on loads to PC, Thumb BLX, doubleword
loads and stores, and signed halfword multiplies. The shared WRAM register
now controls which CPU can access each bank.

New Super Mario Bros. issued a normal game-card read beyond the two boot
programs. The card data port now serves reads from the supplied image and
tracks completion, DMA requests, and interrupt flags. EZDS06 stores the
transfer in progress. ROM bytes stay outside the snapshot.

Direct boot now fills the card ID and header fields that games read from RAM.
The ARM7 BIOS also handles sound-bias changes during startup. In headless
checks, New Super Mario Bros. displayed its Nintendo startup screen by frame
90 and Super Mario 64 DS displayed its startup screen by frame 60.
Final Fantasy Tactics A2 drew its opening artwork by frame 60. These checks
confirm visible commercial startup. They do not establish gameplay
compatibility.

New Super Mario Bros. stayed on its startup screen for two reasons. The
ARM7 sound driver called GetVolumeTable, which was missing, and the CPU ran
off into empty memory. The BIOS now supplies the sine, pitch and volume
tables. The ARM9 then waited on a screen fade whose step was always zero,
because the hardware divider was missing. The divide and square-root unit now
gives its results as soon as an input is written.

The game next reported that it could not erase its save data. The card's
save chip now covers small and large EEPROM, FRAM and flash. The image does
not name the chip. A saved file's size identifies it. For a new game, the
length of the first page read gives the address width. Cards with an infrared
port send a leading zero before each command. EZDS07 stores the chip and its
contents. Older states leave the current save as it is.

With these changes, New Super Mario Bros. reached its title menu by frame
300. Super Mario 64 DS and Mario Party DS reached their title screens by
frame 900. Reloading the Mario save gave back the same bytes.

The next round added the rest of the 2D engine, a geometry engine and a
software 3D renderer. These faults kept games from starting:

- A card read with a repeating one-word DMA stopped after its first word.
- DMA completion raised the wrong interrupt bits. They are 8 to 11.
- The ARM9 wait-for-interrupt instruction was decoded wrongly and never slept.
- An interrupt during WaitByLoop was held until the wait ended. The wait now
  runs in short parts, and interrupts come in between them.
- Mario Kart DS and Pokémon HeartGold write default Wi-Fi settings when they
  find none. The firmware's settings area now accepts writes.
- A restored geometry matrix did not reach the next vertex.

EZDS08 stores the geometry engine and the firmware settings area. The two CPUs
now take turns in slices of 8 bus clocks.
