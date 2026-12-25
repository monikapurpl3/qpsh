# organic uses the release libraries only.
set(VCPKG_BUILD_TYPE release)
vcpkg_from_github(
  OUT_SOURCE_PATH SOURCE_PATH
  REPO cmusphinx/pocketsphinx
  REF v5.1.1
  SHA512 b8e8d346e330f334fcdb3be008431cf6fe5b862dd158bcfc78ae288f3bc650b053ce0c70dcbf13abeb15dcc1de199ae1a6e8d14477834afe02cc99fc72db4dc1
)
# See speech.c.
vcpkg_replace_string("${SOURCE_PATH}/src/pocketsphinx_internal.h" "    char const *senlogdir; /**< Log directory for senone score files. */
};" "    char const *senlogdir; /**< Log directory for senone score files. */
    ps_vad_t *speech_vad;  /* For ps_get_in_speech(). */
    int16 *speech_frame;
    size_t speech_have;
    int speech;
    double speech_time;
};")
set(decoder "${SOURCE_PATH}/src/pocketsphinx.c")
vcpkg_replace_string("${decoder}" "int
ps_get_in_speech(ps_decoder_t *ps)
{
    return (ps->acmod->state == ACMOD_STARTED || ps->acmod->state == ACMOD_PROCESSING);
}
" "@SPEECH@")
vcpkg_replace_string("${decoder}" "    if (no_search)
        acmod_set_grow(ps->acmod, TRUE);

    while (n_samples) {
        int nfr;

        /* Process some data into features. */
        if ((nfr = acmod_process_raw(" "    if (ps->speech_vad)
        speech_listen(ps, data, n_samples);
    if (no_search)
        acmod_set_grow(ps->acmod, TRUE);

    while (n_samples) {
        int nfr;

        /* Process some data into features. */
        if ((nfr = acmod_process_raw(")
vcpkg_replace_string("${decoder}" "    ps_free_searches(ps);
    dict_free(ps->dict);
    dict2pid_free(ps->d2p);
    acmod_free(ps->acmod);
    logmath_free" "    ps_vad_free(ps->speech_vad);
    ckd_free(ps->speech_frame);
    ps_free_searches(ps);
    dict_free(ps->dict);
    dict2pid_free(ps->d2p);
    acmod_free(ps->acmod);
    logmath_free")
file(READ "${CMAKE_CURRENT_LIST_DIR}/speech.c" SPEECH)
configure_file("${decoder}" "${decoder}" @ONLY)
if(VCPKG_TARGET_IS_WINDOWS)
  # Programs that want no log name Unix' file for it, FFmpeg for one.
  vcpkg_replace_string("${SOURCE_PATH}/src/util/err.c" "    if ((newfp = fopen(path, \"a\")) == NULL)" "    if (strcmp(path, \"/dev/null\") == 0)
        path = \"NUL\";
    if ((newfp = fopen(path, \"a\")) == NULL)")
endif()
vcpkg_cmake_configure(SOURCE_PATH "${SOURCE_PATH}")
vcpkg_cmake_install()
# Where it was before version 5, with what that version had: FFmpeg wants both.
file(COPY "${CMAKE_CURRENT_LIST_DIR}/pocketsphinx.h" DESTINATION "${CURRENT_PACKAGES_DIR}/include/pocketsphinx")
file(GLOB tools RELATIVE "${CURRENT_PACKAGES_DIR}/bin" "${CURRENT_PACKAGES_DIR}/bin/*.exe")
list(TRANSFORM tools REPLACE "\\.exe$" "")
vcpkg_copy_tools(TOOL_NAMES ${tools} AUTO_CLEAN)
vcpkg_fixup_pkgconfig()
if(VCPKG_TARGET_IS_WINDOWS AND NOT VCPKG_TARGET_IS_MINGW)
  # These are for GCC: there is no m.lib.
  file(GLOB pcs "${CURRENT_PACKAGES_DIR}/lib/pkgconfig/*.pc" "${CURRENT_PACKAGES_DIR}/debug/lib/pkgconfig/*.pc")
  foreach(pc ${pcs})
    file(READ "${pc}" text)
    foreach(flag -lm -openmp -fopenmp)
      string(REGEX REPLACE " ${flag}([ \r\n])" "\\1" text "${text}")
    endforeach()
    file(WRITE "${pc}" "${text}")
  endforeach()
endif()
file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug/include" "${CURRENT_PACKAGES_DIR}/debug/share")
vcpkg_install_copyright(FILE_LIST "${SOURCE_PATH}/LICENSE")
