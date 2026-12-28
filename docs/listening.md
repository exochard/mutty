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
