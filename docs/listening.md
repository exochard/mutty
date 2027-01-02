# Comparing a passage by ear

Choose a passage you know. For example, take the twelve seconds starting at 30 seconds.

```sh
mutty --compare 30..42 song.flac trial
```

Play `trial/A.wav` and `trial/B.wav` at the same volume with tuning and automatic volume adjustment off. Write down which you prefer, if either, before you read `trial/key.txt`. A fresh directory gives you a new random assignment. The key also gives the loudness of both excerpts before matching.

mutty measures the whole song to choose its settings. It runs the filters from the start of the song and accounts for their delay when cutting the excerpt. The other copy comes straight from the stereo decoder. Each file gets a constant gain so the excerpts have the same integrated loudness. This can only turn them down. Both have at least 1 dB of sample headroom. A reconstructed peak between samples can be higher.

## Listening check, 28 December 2026

Eight twelve-second passages covered rock and metal, hip-hop, jazz fusion, acoustic music and electronic music. Each went through the default tuning twice, first alone and then with `cmf-buds-pro-2` at its default strength of 85%. That made sixteen pairs of 48 kHz stereo WAV files.

FFmpeg's EBU R128 meter reported equal loudness within each pair to the displayed 0.1 LU. The highest true peak across all files was −0.9 dBTP.

| Median change from the matched source, dB | Tuning alone | With CMF correction |
| --- | ---: | ---: |
| 25–120 Hz | +1.76 | +0.35 |
| 120–400 Hz | −1.51 | −3.29 |
| 400–3500 Hz | −0.82 | +0.11 |
| 3500–16000 Hz | +1.54 | +2.71 |
| Short peaks relative to average power | +0.04 | −0.03 |
| Side relative to mid | +0.08 | +0.75 |

The clearest shift with the headphone profile was the drop in the low mids. One rock passage lost 4.18 dB in that band. The acoustic passage gained 4.74 dB above 3.5 kHz. Short blind previews gave no consistent preference. Judging the correction itself takes a listen on the intended headphones.

The band readings sum spectral energy across both channels. The short peaks are the 99th percentile of power in one-millisecond windows. Side and mid use the difference and sum of the channels. Their ratio varied considerably. With tuning alone the change ranged from −3.33 to +1.08 dB across tracks.

A separate check sent identical sine waves to both channels at 70, 997 and 5000 Hz at half scale, then at 997 Hz at 98% of full scale. Over the middle two seconds of each four-second tone, the channels stayed identical and combined harmonic power was more than 127 dB below the fundamental. Steady tones tell us little about a limiter on a drum hit.

## Listening check, 29 December 2026

The limiter now looks ahead 8 ms. At 48 kHz the full chain delays both paths by 588 frames (12.25 ms), up from 396. The extra 4 ms lets the gain fall more gradually around a hit. Stage 1 also eases into its strike limit and reduces widening when the room control already widens the mix. A local rise in the low mids no longer triggers a cut if the band is below the reference. Headphone correction still follows dynamics.

This check used a fresh set of passages. Each comparison covered seconds 30–42 of Enter Sandman, Smells Like Teen Spirit, Time Limit, Come As You Are (MTV Unplugged), Parabola, HUMBLE, Veridis Quo and Playing God. The baseline was commit `9412fcf`. Both versions used the defaults and the same files, with CMF Buds Pro 2 at 85% for the headphone runs.

| Median change from matched source, dB | Before | After | CMF before | CMF after |
| --- | ---: | ---: | ---: | ---: |
| 25–120 Hz | +0.29 | +0.50 | −0.94 | −0.76 |
| 120–400 Hz | −0.35 | −0.25 | −2.12 | −2.03 |
| 400–3500 Hz | −0.10 | −0.11 | +1.19 | +1.12 |
| 3500–16000 Hz | +0.29 | −0.01 | +1.75 | +1.48 |
| Short peaks relative to average power | +0.10 | +0.08 | −0.18 | −0.14 |
| Side relative to mid | +0.53 | +0.09 | +1.74 | +1.06 |

With tuning alone the side-to-mid change ranged from −0.52 to +0.91 dB, previously −0.54 to +1.60. The mix matters. On Time Limit the old stage and room controls added 1.65 dB to this ratio, then CMF added 1.38 dB. On Enter Sandman the same steps changed it by −0.33 and +0.72 dB. The stage narrows the low bass and opens the highs. Even equal EQ on both channels can move the ratio when the sides carry different frequencies from the centre.

With CMF, listen for body on Parabola (−2.10 dB in the low mids) and brightness on Veridis Quo (+2.91 dB above 3.5 kHz). Before matching, the tuned excerpts were 0.26 to 2.40 LU quieter than the decoded source. The player matches against a delayed, levelled reference with limiting. The blind files use the decoder directly for the source and match each passage separately. FFmpeg reported equal loudness within each final pair to 0.1 LU and a maximum true peak of −0.6 dBTP.

### How the limiter changed attacks

A probe recorded both sides of the limiter with CMF active. For each attack it aligned the signals and fitted one gain across both channels over the first 5 ms. The residual measures how much the gain moves within that window. It includes intentional gain changes. It cannot establish audible distortion or identify which instrument made a hit.

| Passage | Attacks | Residual before, dB | Residual after, dB | Largest gain reduction before → after, dB |
| --- | ---: | ---: | ---: | ---: |
| Enter Sandman | 59 | −37.47 | −43.30 | 3.22 → 3.44 |
| Smells Like Teen Spirit | 46 | −50.01 | −55.69 | 2.68 → 2.66 |
| Time Limit | 48 | −31.83 | −37.50 | 2.47 → 2.26 |
| Playing God | 33 | −43.85 | −45.02 | 2.04 → 2.78 |

The same attack times were used for both runs. A candidate's mean power over 5 ms had to exceed the 90th percentile of the source's 1 ms power. They were ranked by the rise over the preceding 20 ms, keeping peaks more than 100 ms apart. Residual power is relative to limiter input power across the selected windows.

### Steady tones and processing cost

Repeating the four tone checks through `--compare` exposed a difference from the earlier result. On the baseline build the 70 Hz tone had harmonics at −99.1 dB relative to the fundamental. Running each effect separately traced the change to detail lift as the upper bands fell quiet. Detail now tapers off when a band carries little of the recent signal. The reading fell to −156.6 dB. All four final pairs of channels were identical, with harmonic power at least 156 dB below the fundamental.

A release-mode probe timed Smells Like Teen Spirit on an x86-64 desktop. It decoded the song first, then timed analysis and recipe selection separately. Playback used the first 42 seconds. Values are medians of three runs.

| Operation | Before | After |
| --- | ---: | ---: |
| Whole-song analysis | 208 ms | 187 ms |
| Recipe selection with CMF | 1441 ms | 995 ms |
| Stereo frame without CMF | 71.5 ns | 56.0 ns |
| Stereo frame with CMF | 90.5 ns | 74.3 ns |

The dry loudness check now runs just the gain, delay and limiter. When a level changes, only that path needs another pass. Live bypass keeps the effects running for a smooth return to tuning. Analysis reuses its FFT buffers.

One complete render of the 16 pairs took 35.0 seconds before and 20.7 seconds after, including decoding and file writes. Those times depend on system load. Android playback can use a separate FFmpeg equalizer when LADSPA is unavailable. These measurements cover the Rust chain.

## Direct comparison with `acca056`, 29 December 2026

The same eight passages now compare two versions of the tuning engine. Both runs started at the beginning of each song and used the recipe for the whole recording. Playback copies keep the output gain. Matched copies use one constant attenuation per excerpt. FFmpeg measured at most 0.02 LU between versions in the 16 matched pairs, with a highest true peak of −1.05 dBTP.

### CMF Buds Pro 2

The profile keeps its original target. A least-squares fit now chooses the centre frequency, Q and gain of each of the 14 filters together across 44.1, 48 and 96 kHz. Previously the player fitted gains at the same fixed centres used for the music. The new coefficients are stored with the profile. No song needs to fit them again.

At 85% strength and 48 kHz, RMS error fell from 0.190 to 0.024 dB. The largest error fell from 1.012 to 0.128 dB. This checks 2,001 logarithmically spaced frequencies from 20 to 19,871 Hz against the stored correction. The actual sound at the eardrum depends on the fit of the buds and their response.

### Attacks and loudness

A peak near the ceiling now leaves less room for extra strike. The room returns as the peak decays. Output trim follows both stages, so gain chosen for a headphone profile cannot change what the strike detector hears.

With CMF, the attack residual on Time Limit fell from −37.50 to −45.22 dB and on Playing God from −45.02 to −49.55 dB. Enter Sandman moved from −43.30 to −43.25 dB. Across the eight full songs the largest loudness loss against the decoder fell from 2.23 to 1.04 LU with CMF, and from 1.41 to 0.57 LU with tuning alone.

There is an exact bound on the initial gain for a fixed processed signal. Let D be desired loudness, T the estimated treated loudness, P the highest sample peak in dB and Q the 99.9th percentile of one-millisecond peaks in dB on the retained passages. The initial gain must satisfy all three inequalities.

```
g ≤ D − T
g ≤ 2.5 − Q
g ≤ 5.5 − P
```

The minimum of the three right-hand sides satisfies all three. Any larger gain violates at least one. On Playing God with CMF, the bounds were 0.974, 0.813 and 1.551 dB. That leaves 0.161 dB of the desired boost unavailable even before limiting. The final loudness check can lower gain further. This bound applies only to the chosen waveform and peak allowances. Changing the waveform changes the bound.

### Cost

On the same desktop, median recipe time across the eight already decoded songs fell from 637 to 480 ms without CMF and from 741 to 607 ms with it. The playback probe included loudness metering and passage capture. Its median cost per stereo frame fell from 65.0 to 60.5 ns without CMF and from 84.5 to 80.1 ns with it. These are separate runs from the single-song timing above.

## Bass behind a headphone profile

2 January 2027. Thirty songs, a minute of each, tuned against the decoded source at equal loudness, in decibels. Each figure is the median.

| | 60–120 Hz | 120–300 Hz | 3–8 kHz |
| --- | --- | --- | --- |
| CMF Buds Pro 2, before | −1.1 | −2.5 | +2.6 |
| CMF Buds Pro 2, now | +0.1 | −1.7 | +1.9 |
| No profile, before | +0.3 | −0.4 | +0.9 |
| No profile, now | +0.3 | −0.3 | +0.7 |

A profile for bass-heavy earbuds takes bass out, and matching the loudness afterwards raised everything else. The room took a little more in the same way. Each song now gets a shelf below 180 Hz behind the headphone filters, as large as it takes to leave 25–140 Hz where the song had it. Bass turned down in the settings stays down.

Three stages are gone: one thinned the low mids while they covered other parts, one raised quiet passages, and one dipped the sound after a hit. In the median song each changed something about 35 dB below the music. The lift on drum hits, at 24 dB below, stays. Without the third stage every band in the table moved by less than 0.1 dB.
