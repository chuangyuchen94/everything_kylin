cmake_minimum_required(VERSION 3.16)
project(ksearchgui LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 14)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

find_package(Qt5 5.12 REQUIRED COMPONENTS Widgets)
find_package(X11 REQUIRED)

add_executable(ksearchgui
    resources.qrc
    src/main.cpp
    src/mainwindow.cpp
    src/mainwindow.h
    src/configwizard.cpp
    src/configwizard.h
    src/daemonclient.cpp
    src/daemonclient.h
    src/queryworker.cpp
    src/queryworker.h
    src/hotkey.cpp
    src/hotkey.h
)

target_link_libraries(ksearchgui PRIVATE Qt5::Widgets X11::X11)
target_compile_options(ksearchgui PRIVATE -Wall -Wextra -finput-charset=UTF-8 -fexec-charset=UTF-8)
