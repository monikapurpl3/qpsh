
/* ps_get_in_speech() as before version 5: whether the sound given last was
 * speech. (It became "always yes", and programs that wait for a pause
 * to ask what was said, FFmpeg for one, waited forever.) The detector is the
 * library's own, and only runs once a program has asked. */
static void
speech_listen(ps_decoder_t *ps, int16 const *data, size_t n_samples)
{
    size_t size = ps_vad_frame_size(ps->speech_vad);
    double frame = (double) size / ps_vad_sample_rate(ps->speech_vad);

    while (n_samples) {
        size_t n = size - ps->speech_have;
        int voiced;
        if (n > n_samples)
            n = n_samples;
        memcpy(ps->speech_frame + ps->speech_have, data, n * sizeof(*data));
        ps->speech_have += n;
        data += n;
        n_samples -= n;
        if (ps->speech_have < size)
            return;
        ps->speech_have = 0;
        voiced = ps_vad_classify(ps->speech_vad, ps->speech_frame) == PS_VAD_SPEECH;
        /* A tenth of a second of it starts speech, half a second without
         * ends it: about what the defaults were. */
        ps->speech_time = voiced == ps->speech ? 0 : ps->speech_time + frame;
        if (ps->speech_time >= (ps->speech ? 0.5 : 0.1)) {
            ps->speech = !ps->speech;
            ps->speech_time = 0;
        }
    }
}

int
ps_get_in_speech(ps_decoder_t *ps)
{
    if (ps->acmod->state != ACMOD_STARTED && ps->acmod->state != ACMOD_PROCESSING)
        return 0;
    if (ps->speech_vad == NULL) {
        ps->speech_vad = ps_vad_init(PS_VAD_LOOSE, (int) ps_config_float(ps->config, "samprate"), 0);
        if (ps->speech_vad == NULL)
            return 1;
        ps->speech_frame = ckd_calloc(ps_vad_frame_size(ps->speech_vad), sizeof(*ps->speech_frame));
    }
    return ps->speech;
}

