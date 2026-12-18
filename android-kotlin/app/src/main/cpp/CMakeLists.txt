cmake_minimum_required(VERSION 3.22.1)
project(micdroid C)

add_library(micdroid_native SHARED aaudio_capture.c)
target_compile_options(micdroid_native PRIVATE -Wall -Wextra -Werror)
target_link_libraries(micdroid_native aaudio log)
