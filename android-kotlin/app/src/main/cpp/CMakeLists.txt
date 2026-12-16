cmake_minimum_required(VERSION 3.22.1)
project(usbmic C)

add_library(usbmic_native SHARED aaudio_capture.c)
target_compile_options(usbmic_native PRIVATE -Wall -Wextra -Werror)
target_link_libraries(usbmic_native aaudio log)
