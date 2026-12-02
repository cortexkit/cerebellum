#include <gtk/gtk.h>
#include <stdio.h>

static const char *result_path;
static unsigned presses;
static unsigned releases;

static void report(void) {
    char state[96];
    g_snprintf(state, sizeof state, "%u %u\n", presses, releases);
    if (!g_file_set_contents(result_path, state, -1, NULL))
        g_error("cannot write fixture results");
}

#if GTK_MAJOR_VERSION >= 4
static gboolean button_event(GtkEventControllerLegacy *controller, GdkEvent *event, gpointer data) {
    (void)controller;
    (void)data;
    switch (gdk_event_get_event_type(event)) {
    case GDK_BUTTON_PRESS:
        ++presses;
        report();
        break;
    case GDK_BUTTON_RELEASE:
        ++releases;
        report();
        break;
    default:
        break;
    }
    return GDK_EVENT_PROPAGATE;
}
#else
static gboolean button_event(GtkWidget *widget, GdkEventButton *event, gpointer data) {
    (void)widget;
    (void)data;
    if (event->type == GDK_BUTTON_PRESS)
        ++presses;
    if (event->type == GDK_BUTTON_RELEASE)
        ++releases;
    report();
    return FALSE;
}
#endif

int main(int argc, char **argv) {
    if (argc != 2)
        return 2;
    result_path = argv[1];
    g_set_prgname("Native Pointer Fixture");
    g_set_application_name("Native Pointer Fixture");
#if GTK_MAJOR_VERSION >= 4
    gtk_init();
    GtkWidget *window = gtk_window_new();
    gtk_window_set_title(GTK_WINDOW(window), "Native Pointer Fixture (GTK 4)");
#else
    gtk_init(&argc, &argv);
    GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    gtk_window_set_title(GTK_WINDOW(window), "Native Pointer Fixture");
#endif
    gtk_window_set_default_size(GTK_WINDOW(window), 320, 160);
    GtkWidget *surface = gtk_fixed_new();
    GtkWidget *button = gtk_button_new_with_label("Pointer Surface");
    GtkWidget *password = gtk_entry_new();
    gtk_widget_set_size_request(button, 130, 86);
    gtk_fixed_put(GTK_FIXED(surface), button, 15, 15);
    gtk_entry_set_visibility(GTK_ENTRY(password), FALSE);
    gtk_widget_set_size_request(password, 130, 45);
    gtk_fixed_put(GTK_FIXED(surface), password, 160, 20);
#if GTK_MAJOR_VERSION >= 4
    gtk_window_set_child(GTK_WINDOW(window), surface);
    GtkEventController *controller = gtk_event_controller_legacy_new();
    gtk_event_controller_set_propagation_phase(controller, GTK_PHASE_CAPTURE);
    g_signal_connect(controller, "event", G_CALLBACK(button_event), NULL);
    gtk_widget_add_controller(surface, controller);
    gtk_window_present(GTK_WINDOW(window));
    report();
    GMainLoop *loop = g_main_loop_new(NULL, FALSE);
    g_main_loop_run(loop);
#else
    g_signal_connect(window, "destroy", G_CALLBACK(gtk_main_quit), NULL);
    gtk_container_add(GTK_CONTAINER(window), surface);
    gtk_widget_add_events(button, GDK_BUTTON_PRESS_MASK | GDK_BUTTON_RELEASE_MASK);
    g_signal_connect(button, "button-press-event", G_CALLBACK(button_event), NULL);
    g_signal_connect(button, "button-release-event", G_CALLBACK(button_event), NULL);
    gtk_widget_show_all(window);
    report();
    gtk_main();
#endif
    return 0;
}
