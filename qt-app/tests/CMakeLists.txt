add_executable(tst_anchor_qt
    tst_anchor_qt.h
    tst_anchor_qt.cpp
    tst_host_client.cpp
    tst_dialogs.cpp
    tst_updater.cpp
)
target_link_libraries(tst_anchor_qt PRIVATE anchor_qt_lib Qt6::Test)
if(WIN32)
    target_link_libraries(tst_anchor_qt PRIVATE bcrypt)
endif()

get_filename_component(QT_BIN_DIR "${Qt6_DIR}/../../../bin" ABSOLUTE)
add_test(NAME tst_anchor_qt COMMAND tst_anchor_qt)
set_tests_properties(tst_anchor_qt PROPERTIES
    ENVIRONMENT_MODIFICATION
        "PATH=path_list_prepend:${QT_BIN_DIR};QT_QPA_PLATFORM=set:offscreen"
)
