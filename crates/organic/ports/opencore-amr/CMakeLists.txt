cmake_minimum_required(VERSION 3.20)
project(opencore-amr LANGUAGES C CXX)
include(unix.cmake)

# Every file of these folders except the ones the Makefile.am leaves out.
set(amr opencore/codecs_v2/audio/gsm_amr)
file(GLOB nb ${amr}/amr_nb/dec/src/*.cpp ${amr}/amr_nb/enc/src/*.cpp ${amr}/amr_nb/common/src/*.cpp)
list(FILTER nb EXCLUDE REGEX "/(decoder_gsm_amr|pvgsmamrdecoder|gsmamr_encoder_wrapper|common/src/(bits2prm|copy|div_32|l_abs|r_fft|vad1|vad2))\\.cpp$")
file(GLOB wb ${amr}/amr_wb/dec/src/*.cpp)
list(FILTER wb EXCLUDE REGEX "/decoder_amr_wb\\.cpp$")
organic_library(opencore-amrnb
  VERSION 0.1.6
  DESCRIPTION "OpenCORE Adaptive Multi Rate (AMR) codec, narrowband"
  SOURCES amrnb/wrapper.cpp ${nb}
  INCLUDES oscl ${amr}/amr_nb/dec/src ${amr}/amr_nb/common/include ${amr}/amr_nb/dec/include ${amr}/common/dec/include ${amr}/amr_nb/enc/src
  HEADERS amrnb/interf_dec.h amrnb/interf_enc.h
  HEADER_DIR opencore-amrnb
  SYMBOLS amrnb/opencore-amrnb.sym)
organic_library(opencore-amrwb
  VERSION 0.1.6
  DESCRIPTION "OpenCORE Adaptive Multi Rate (AMR) codec, wideband decoder"
  SOURCES amrwb/wrapper.cpp ${wb}
  INCLUDES oscl ${amr}/amr_wb/dec/src ${amr}/amr_wb/dec/include ${amr}/common/dec/include
  HEADERS amrwb/dec_if.h amrwb/if_rom.h
  HEADER_DIR opencore-amrwb
  SYMBOLS amrwb/opencore-amrwb.sym)
