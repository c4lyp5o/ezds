use ezds::console::Console;
fn image() -> Vec<u8> {
    let mut data = vec![0; 1024];
    let mut words = |at: usize, list: &[u32]| {
        for (i, v) in list.iter().enumerate() {
            data[at + i * 4..at + i * 4 + 4].copy_from_slice(&v.to_le_bytes())
        }
    };
    words(
        32,
        &[
            512, 0x02000000, 0x02000000, 64, 768, 0x03800000, 0x03800000, 24,
        ],
    );
    // ARM7 publishes 15 through IPCSYNC.
    words(
        768,
        &[
            0xe59f000c, 0xe3a0100f, 0xe5c01001, 0xef000005, 0xeafffffd, 0x04000180,
        ],
    );
    // ARM9 turns on both engines and uses the ARM7 message as the red level.
    words(
        512,
        &[
            0xe3a00301, 0xe3a01801, 0xe5801000, 0xe2802a01, 0xe5821000, 0xe5d03180, 0xe353000f,
            0x1afffffc, 0xe3a00405, 0xe5803000, 0xe3a01cff, 0xe5801400, 0xef000005, 0xeafffffd,
        ],
    );
    data
}
#[test]
fn dual_boot() {
    let mut c = Console::from_image(&image()).unwrap();
    c.run_frame();
    assert!(c.frame().pixels[..49152].iter().all(|&p| p == 0x7b0000));
    assert!(c.frame().pixels[49152..].iter().all(|&p| p == 0x00c5ff));
    let s = c.save();
    c.run_frame();
    let next = c.save();
    assert!(c.load(&s[..s.len() - 1]).is_err());
    assert_eq!(c.save(), next);
    c.load(&s).unwrap();
    c.run_frame();
    assert_eq!(c.save(), next);
}
#[test]
fn invalid() {
    assert!(Console::from_image(&image()[..600]).is_err())
}

#[test]
fn previous_state_without_bios_delay_still_loads() {
    let mut console = Console::from_image(&image()).unwrap();
    console.run_frame();
    let current = console.save();
    // EZDS10 adds the clock chip and the timing. Older states have none, so
    // compare what comes before that.
    let untimed = &current[6..current.len() - 76];
    let same = |console: &Console| console.save()[6..][..untimed.len()] == *untimed;
    let mut previous = current[..current.len() - 76].to_vec();
    previous[..6].copy_from_slice(b"EZDS09");
    console.load(&previous).unwrap();
    assert!(same(&console));
    // EZDS09 adds the sound channels.
    let silent = &current[..current.len() - 76 - 652];
    let mut previous = silent.to_vec();
    previous[..6].copy_from_slice(b"EZDS08");
    console.load(&previous).unwrap();
    assert!(same(&console));
    // EZDS08 adds the geometry engine, here with nothing drawn yet, and the
    // writable part of the firmware.
    let before = &silent[..silent.len() - 4816 - 1537];
    let mut previous = before.to_vec();
    previous[..6].copy_from_slice(b"EZDS03");
    // Header, two CPU records and the bus clock precede the BIOS deadlines.
    let delay_offset = 18 + 2 * 170 + 8;
    previous.drain(delay_offset..delay_offset + 16);
    // EZDS07 adds the save chip, and the two before it the SPI bus and card.
    let chip = 20;
    previous.truncate(previous.len() - 29 - chip);
    console.load(&previous).unwrap();
    assert!(same(&console));
    let mut previous = before.to_vec();
    previous[..6].copy_from_slice(b"EZDS07");
    console.load(&previous).unwrap();
    assert!(same(&console));
    let mut previous = before[..before.len() - chip].to_vec();
    previous[..6].copy_from_slice(b"EZDS06");
    console.load(&previous).unwrap();
    assert!(same(&console));
}

#[test]
fn save_file_is_written_only_when_the_game_saves() {
    let path = std::env::temp_dir().join(format!("ezds-boot-{}.sav", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut data = image();
    // ARM7 takes the card, enables writes and stores two bytes at address 5.
    let mut code = vec![
        0xe59f0044u32, // LDR r0, =0x040001a0
        // Count to 256 while ARM9 hands over the card.
        0xe3a02c01,
        0xe2522001,
        0x1afffffd,
    ];
    for (control, byte) in [
        (0u32, 6u32),
        (0x40, 2),
        (0x40, 0),
        (0x40, 5),
        (0x40, 0x2a),
        (0, 0x2b),
    ] {
        code.extend([
            0xe3a01ca0,           // MOV r1, #0xa000
            0xe3811000 | control, // ORR r1, r1, #control
            0xe1c010b0,           // STRH r1, [r0]
            0xe3a01000 | byte,    // MOV r1, #byte
            0xe1c010b2,           // STRH r1, [r0, #2]
        ]);
    }
    code.push(0xeafffffe);
    code[0] = 0xe59f0000 | ((code.len() as u32 - 2) * 4);
    code.push(0x040001a0);
    data.resize(768 + code.len() * 4, 0);
    for (i, word) in code.iter().enumerate() {
        data[768 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
    }
    data[60..64].copy_from_slice(&(code.len() as u32 * 4).to_le_bytes());
    // ARM9 hands the card slot to ARM7 through EXMEMCNT.
    for (i, word) in [
        0xe3a00301u32,
        0xe3a01b02,
        0xe2802f81,
        0xe1c210b0,
        0xeafffffe,
    ]
    .iter()
    .enumerate()
    {
        data[512 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
    }
    let mut console = Console::from_image(&data).unwrap();
    console.read_backup(&path).unwrap();
    console.write_backup(&path).unwrap();
    assert!(!path.exists());
    console.run_frame();
    console.write_backup(&path).unwrap();
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(
        (saved.len(), &saved[5..8]),
        (0x2000, &[0x2a, 0x2b, 0xff][..])
    );
    let mut fresh = Console::from_image(&data).unwrap();
    fresh.read_backup(&path).unwrap();
    assert_eq!(fresh.backup(), saved);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_waiting_loop_still_sees_the_other_cpu() {
    let mut data = image();
    let mut words = |at: usize, list: &[u32]| {
        for (i, v) in list.iter().enumerate() {
            data[at + i * 4..at + i * 4 + 4].copy_from_slice(&v.to_le_bytes())
        }
    };
    // ARM7 counts to 20000, stores 1 in main memory, then sleeps.
    words(
        768,
        &[
            0xe3a01c4e, 0xe2511001, 0x1afffffd, 0xe3a00402, 0xe3a01001, 0xe5801800, 0xeafffffe,
        ],
    );
    words(60, &[28]);
    // ARM9 polls for it, then stores the line number beside it.
    words(
        512,
        &[
            0xe3a00402, 0xe5901800, 0xe3510000, 0x0afffffc, 0xe3a02301, 0xe1d210b6, 0xe5801804,
            0xeafffffe,
        ],
    );
    let mut c = Console::from_image(&data).unwrap();
    c.run_frame();
    let state = c.save();
    // Main memory follows the header, CPUs, clocks, DMA, timers and TCM.
    let ram = 18 + 2 * 170 + 24 + 64 + 16 + 49152;
    let word = |at: usize| u32::from_le_bytes(state[ram + at..][..4].try_into().unwrap());
    // 19968 rounds of four clocks (a taken branch is three), 2130 to a line.
    assert_eq!(word(0x800), 1);
    assert!((36..=39).contains(&word(0x804)), "line {}", word(0x804));
}

#[test]
fn a_waiting_loop_takes_a_timer_interrupt() {
    let mut data = image();
    // ARM7 sets its interrupt handler, turns on timer 0, then loops in place.
    let program: [u32; 15] = [
        0xe28f1024, // add r1, pc, #36 (the handler)
        0xe3a00301, // mov r0, #0x04000000
        0xe5001004, // str r1, [r0, #-4] (the vector)
        0xe3a01001, // mov r1, #1
        0xe5801208, // str r1, [r0, #0x208]
        0xe3a01008, // mov r1, #8
        0xe5801210, // str r1, [r0, #0x210]
        0xe59f1010, // ldr r1, =timer
        0xe5801100, // str r1, [r0, #0x100]
        0xeafffffe, // b .
        0xe1a00000, // nop
        // Handler: store 1 in main memory, then stay.
        0xe3a00402, // mov r0, #0x02000000
        0xe5800800, // str r0, [r0, #0x800]
        0xeafffffe, // b .
        0x00c0f000, // reload 0xf000, on, with its interrupt
    ];
    for (i, v) in program.iter().enumerate() {
        data[768 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
    }
    data[60..64].copy_from_slice(&60u32.to_le_bytes());
    let mut c = Console::from_image(&data).unwrap();
    c.run_frame();
    let state = c.save();
    let ram = 18 + 2 * 170 + 24 + 64 + 16 + 49152;
    assert_eq!(state[ram + 0x800..][..4], 0x02000000u32.to_le_bytes());
}
