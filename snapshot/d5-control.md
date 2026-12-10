# D5 NEXT control report 0x03

Device 0C70:F00E, HID usage page 0xFF00. Probe: `tools/d5_probe` (own crate, hidapi). `snapshot/raw/d5_control_backup.bin` is a synthetic report (809 bytes, ID 0x03 + 806 payload + CRC) with the layout below, used as a test fixture.

## Priority answers (PID)

1. Mode byte. Both subgroups are in mode 1 (set-point / PID controller): fan at 0x41 mode=1, pump at 0x96 mode=1. Mode values per liquidctl doc: 0 manual preset, 1 PID, 2 curve. The aquasuite manual names the same controllers (power preset, temperature set point, curve controller, plus a flow controller for the pump only).
2. Block layout: see next section.
3. PID location: on the device (inferred from evidence, not tested by stopping the service, which is forbidden). Evidence: Aqua Computer forum answer "USB only required for RGBpx and firmware updates ... all settings (including fan curve) are saved on the pump"; manual 6.2 "an USB connection is not required for operation" and 6.1 "aquasuite will overwrite settings made on the device itself" (aquasuite is only a writer of the stored config); manual 10.6 "settings in the D5 NEXT will be used" when aquabus detaches; kernel docs "controlled using temperature curves directly from the pump"; product page "Eight further values can be transferred from the PC to the D5 NEXT" (only the software-sensor inputs need the service). Expect the regulation to continue with aquasuite stopped; only software-sensor inputs would go stale.
4. Inputs: manual 10.2/11.2: "one of the up to nine available temperature sensors" = internal coolant sensor + 8 software sensors, unassigned ones read 0x7FFF (n/a). The transport report for software sensors is not documented.

## CRC

- Self-check: hand-written CRC-16/USB (poly 0x8005 reflected = 0xA001, init 0xFFFF, xorout 0xFFFF) on "123456789" = 0xB4C8 (pass).
- The CRC covers bytes [0x01 .. 0x327), without the report ID, and is stored big-endian at 0x327. The liquidctl code and kernel driver are right; the liquidctl doc sentence "starting at the 0x03 report ID" is wrong.

## Subgroup layout (offsets relative to subgroup base, report incl. ID)

Fan base 0x41, pump base 0x96, each 0x55 bytes (fan 0x41..0x95, pump 0x96..0xEA). Structure is shared with the Octo fan structs in the liquidctl example. Decoded, "verified" = confirmed by kernel/liquidctl/doc, "inferred" = from observed values and manual.

| rel | size | field | status |
|---|---|---|---|
| +0x00 | u8 | mode 0/1/2 | verified |
| +0x01 | u16 BE | preset power, centi-percent (kernel `d5next_ctrl_fan_offsets` 0x42/0x97) | verified; inactive in mode 1 |
| +0x03 | u16 | 0 in both; 0xFFFF in Octo examples | unknown, candidate: sensor source index (0 = coolant) |
| +0x05 | u16 | PID set-point, C x 100 | inferred |
| +0x07 | u16 | P gain | inferred, scale unknown (x100?) |
| +0x09 | u16 | I gain | inferred |
| +0x0B | u16 | D gain | inferred |
| +0x0D | u16 | unknown | unknown |
| +0x0F | u16 | unknown | unknown |
| +0x11 | u16 | unknown, 1 in both | candidate: hold-minimum flag |
| +0x13 | u16 | C x 100 | unknown, candidate: curve start-up temperature |
| +0x15 | 16 x u16 | curve temperatures, C x 100 | verified (liquidctl doc: 16 points) |
| +0x35 | 16 x u16 | curve output, centi-percent | verified |

Not located with certainty: min power, max power, hold-minimum flag, hysteresis, D-time, fallback behaviour, sensor source index. The kernel D5 driver does not implement them (only +0x01 duty and temp offsets at 0x2D); the kernel docs say pump configuration "seems to require sending a complete configuration". The candidates above come from pattern comparison with the Octo example (`00 28 00 14 00 01` tail) and the manual's parameter list; resolving them needs a diff between two reports of known settings (aquasuite saved profile 1 vs live is one such pair: only fan preset 0x42, pump set-point 0x9B, pump curve differ; ask the user to change exactly one setting in aquasuite, then GET again, which is read-only for us).
Software-sensor temp offsets: 0x2D.. (kernel), not decoded here.

## Pump hardware minimum

- Aqua Computer D5 NEXT manual (D5_NEXT_english.pdf, aquacomputer.de handbuecher, ch. 10.3): "output values in percent correlate to the pump speed range from ca. 2000 to 4800 rpm ... 50 % = ca. 3400 rpm, 1 % = ca. 28 rpm. If the selected speed cannot be attained, the pump controller will use the highest stable rotation speed". Ch. 10.5: output range limited by "Minimum power"/"Maximum power". Measured here: 100 % = 4786..4821 rpm, 19.8 % = 2570 rpm (2000 + 0.198 x 2800 = 2554, consistent).
- Aqua Computer forum "D5 Next minimum speed ?" (forum.aquacomputer.de, 2022): "Minimum speed is 1800", "All Aquacomputer D5 pumps have a minimum rpm of around 1800-1900; official statement: makes no sense to run below 1800 rpm". Forum "Firmware Update to 1400 RPM for D5 NEXT" (2019): staff: "the lowest possible value is ~2000 rpm" and firmware cannot change it.
- aquaero 6 manual (easymanua.ls, p.31): "D5 pumps connected via aquabus can generally not be stopped, a power setting of 0 % corresponds to the minimum pump speed"; hold-min-power unchecked means "lowest possible power setting". A D5 on a fan output (not our case) can be switched off.
- Conclusion: 0 % does not stop a D5 NEXT in its own controller; it runs at ~1800..2000 rpm. Practical safe floor: use the device's own floor (15 % since the owner decision 2026-11-05, about 2430 rpm by the calibration curve; the real pump at 15 % has been seen near 1835 rpm) as the minimum our software ever requests; never rely on 0 %. Flow at the floor in this loop is unmeasured. Not found: an official statement of the lowest rpm that still gives adequate flow for a given loop. Coolant range 0..50 C, "the pump must not run dry" (manual 4.7).

## Fan vs pump coupling, SET semantics

- Every SET is the whole 809-byte report (kernel: `aqc_set_ctrl_vals` = GET, patch, CRC, SET report 3, then the secondary report 0x02 `02 00 00 00 02 00 00 00 00 34 C6` after 200 ms; liquidctl: GET, patch, CRC, 0.2 s delay, SET report 3, no 0x02; docs say the device "seems to work fine without it, but official software always sends it"; the 0x02 may be the commit/save-to-flash step, unverified). So a fan SET rewrites the pump subgroup bytes too.
- Is the pump transiently affected? No evidence either way exists in kernel, liquidctl, aquasuite log or files. liquidctl does exactly this for `set_fixed_speed("fan")` and ("pump") in separate calls and the kernel does it for pwm1/pwm2; no pump glitch reports were found, but nothing documents pump rpm during a fan write. The firmware likely re-applies the whole config (possibly resetting PID integrators and restarting the pump controller), which can move the pump output. If a fan SET cannot be shown to leave the pump untouched (it cannot yet), then a fan SET is a pump-affecting action and falls under "pump only with user present" until Stage 1 measures it with the user present.

## Recommendation: who runs the control loop

Firmware PID configured by us as the base, optional software adjustment on top, no pure software duty loop for the pump.
- Firmware PID: runs on the device on the internal coolant sensor, survives daemon crash, PC hang, logoff, aquasuite stop; stored on the pump, even works without USB. Failure mode is benign: it keeps its last config. Downside: only the coolant temperature (and software sensors via the unknown transport) as input; slow loop; no CPU feed-forward.
- Software PID writing duty (mode 0): on crash or hang the preset stays at whatever was last written; no known host watchdog or fallback in the device (unknown, untested). A stuck low value on the pump is the dangerous case. Each update is a full-report SET with the unresolved side effects above, rate-limited ~0.2 s and the kernel notes devices "can not accept reports in quick succession".
- Both: firmware PID/curve stays active as fail-safe floor (pump min power set to the device floor, fan PID or curve with a sane minimum), the daemon only moves slow parameters (e.g. fan set-point or fan preset in a mode the firmware falls back from) at low rate, never the pump below its floor and never switching the pump out of a controller mode. Defer any CPU-temperature feed until the software-sensor transport is captured.
- Sim training does not need control now; collector remains read-only.

## Still unknown

- Which bytes are min power, max power, hold-minimum, hysteresis, sensor index, fallback; scaling of P/I/D; meaning of +0x0D/+0x0F/+0x11/+0x13; value of the pump flow-controller mode byte.
- Whether a full-report SET disturbs the pump; whether 0x02 secondary report is a flash-commit; whether an unsaved SET reverts on power cycle (potential safety net).
- Software-sensor transport and its failure behaviour (host stops sending).
- Pump flow at the 2000 rpm floor in this loop.

## Confirmed by write tests

- A full-report SET without the 0x02 secondary report is read back unchanged and does not disturb the other channel.
- Offsets 0x46 (fan) and 0x9B (pump) are the PID set-points.
- The firmware PID keeps regulating while aquasuite is stopped.
- Not tested: persistence over a power cycle without 0x02.
