// What `audiowaveform-generate` returns and `<library>/waveforms/<md5>.waveform.json` holds (ADR-024).
// Caches made before it have no `version` and hold every 8 kHz sample as a float in `peaks`.
type WaveFormDataType = {
  version: 2;
  // Minimum then maximum of each window of `samplesPerPixel` samples, 16-bit integers (audiowaveform's data).
  peaks: number[];
  sampleRate: number;
  samplesPerPixel: number;
  duration: number;
  // Pitch contour of `extractFrequencies`; null where unvoiced.
  frequencies: (number | null)[];
};
