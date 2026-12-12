using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace Familiar;

/// <summary>A session on screen: its output, the status line under it, the input box, and a
/// dock at the side for what the world adds (spawn windows, stats, the map, web views).</summary>
internal sealed class SessionView : UserControl
{
    public Session Session { get; }
    public OutputView Output { get; }
    public InputBox Input { get; }

    private readonly Grid statusBar = new() { Visibility = Visibility.Collapsed, Margin = new Thickness(4, 6, 4, 0), ColumnSpacing = 10 };
    private readonly TextBlock mcpBadge = new() { Text = "● MCP Connected", Visibility = Visibility.Collapsed, Foreground = new SolidColorBrush(Windows.UI.Color.FromArgb(255, 0x2e, 0xc2, 0x7e)), FontWeight = Microsoft.UI.Text.FontWeights.SemiBold };
    private readonly TextBlock logBadge = new() { Text = "⏺ Logging", Visibility = Visibility.Collapsed, Foreground = new SolidColorBrush(Windows.UI.Color.FromArgb(255, 0xe0, 0x1b, 0x24)), FontWeight = Microsoft.UI.Text.FontWeights.SemiBold };
    private readonly TextBlock status = new() { Visibility = Visibility.Collapsed, TextTrimming = TextTrimming.CharacterEllipsis };
    private readonly TextBlock inputCounter = new() { Visibility = Visibility.Collapsed, HorizontalAlignment = HorizontalAlignment.Right };
    private readonly InfoBar dropped = new() { Severity = InfoBarSeverity.Warning, Title = "Disconnected", IsOpen = false, Margin = new Thickness(0, 8, 0, 0) };
    private bool dismissed;
    private readonly TabView dock = new() { VerticalAlignment = VerticalAlignment.Stretch, IsAddTabButtonVisible = false, TabWidthMode = TabViewWidthMode.SizeToContent, CanReorderTabs = true, CloseButtonOverlayMode = TabViewCloseButtonOverlayMode.OnPointerOver };
    private readonly ColumnDefinition dockColumn = new() { Width = new GridLength(0) };
    private readonly GridSplitter splitter = new() { Width = 12, Visibility = Visibility.Collapsed, ResizeBehavior = GridSplitter.GridResizeBehavior.PreviousAndNext };
    private readonly Dictionary<string, TabViewItem> panels = [];
    private readonly Dictionary<string, WebPane> webPanes = [];
    private readonly Dictionary<string, CodeEditorWindow> editors = [];
    /// <summary>Every open editor. `editors` only has the latest for each reference, and every
    /// scratch editor (/edit) has the same one.</summary>
    private readonly List<CodeEditorWindow> allEditors = [];
    private readonly List<OutputView> spawnViews = [];
    /// <summary>The LLM agent working on this world, in the dock.</summary>
    private AgentPane? agent;
    private double dockWidth = 340;
    /// <summary>The user hid the dock: what the world adds to it doesn't bring it back.</summary>
    private bool dockHidden;

    /// <summary>Asks the window for a tab beside this session's (a puppet's). The last argument
    /// says whether to switch to it.</summary>
    public event Action<string, UIElement, bool>? TabRequested;
    public event Action<UIElement>? TabFocusRequested;

    private string HistoryKey => string.IsNullOrEmpty(Session.WorldName)
        ? $"{Session.Info.Get("world").Str("host")}:{Session.Info.Get("world").Int("port")}"
        : Session.WorldName;

    public SessionView(Session session)
    {
        Session = session;
        var settings = AppState.Settings;
        Output = new OutputView(session.Output, session.Font);
        Input = new InputBox(session.Font, settings.Int("input_history_size"), settings.Bool("spellcheck"), settings.Bool("history_completion"), HistoryKey);
        var caption = Form.Style("CaptionTextBlockStyle");
        var secondary = Form.Brush("TextFillColorSecondaryBrush");
        mcpBadge.Style = caption;
        ToolTipService.SetToolTip(mcpBadge, "MCP 2.1 handshake completed");
        logBadge.Style = caption;
        status.Style = caption;
        status.Foreground = secondary;
        inputCounter.Style = caption;
        inputCounter.Foreground = secondary;
        statusBar.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        statusBar.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        statusBar.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        statusBar.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(mcpBadge, 0);
        Grid.SetColumn(logBadge, 1);
        Grid.SetColumn(status, 2);
        Grid.SetColumn(inputCounter, 3);
        statusBar.Children.Add(mcpBadge);
        statusBar.Children.Add(logBadge);
        statusBar.Children.Add(status);
        statusBar.Children.Add(inputCounter);

        var main = new Grid();
        main.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        main.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        main.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        main.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        Grid.SetRow(dropped, 1);
        Grid.SetRow(statusBar, 2);
        Grid.SetRow(Input, 3);
        // When the connection ends, a bar says why and offers to reconnect.
        var reconnect = new Button { Content = "Reconnect" };
        reconnect.Click += (_, _) => session.Connect();
        dropped.ActionButton = reconnect;
        dropped.Closed += (_, _) => dismissed = true;
        main.Children.Add(dropped);
        Input.Margin = new Thickness(0, 8, 0, 0);
        main.Children.Add(Card(Output));
        main.Children.Add(statusBar);
        main.Children.Add(Input);

        var root = new Grid { Padding = new Thickness(8) };
        root.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star), MinWidth = 240 });
        root.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        root.ColumnDefinitions.Add(dockColumn);
        Grid.SetColumn(splitter, 1);
        Grid.SetColumn(dock, 2);
        dock.Visibility = Visibility.Collapsed;
        root.Children.Add(main);
        root.Children.Add(splitter);
        root.Children.Add(dock);
        Content = root;
        dock.TabCloseRequested += (_, e) =>
        {
            if (e.Tab.Tag is string id && id.StartsWith("web:")) CloseWebView(id[4..]);
            else if (e.Tab.Tag is "agent") Session.AgentStop();
        };

        Output.FindClosed += Input.FocusInput;
        Output.LinkClicked += session.FollowLink;
        Output.GridSizeChanged += session.Resize;
        Output.TypingStarted += Input.FocusInput;
        Input.Submitted += (text, secret) =>
        {
            Output.ClearSelection();
            Output.ScrollToEnd();
            session.Submit(text, secret);
        };
        Input.Key = e =>
        {
            if (Keys.Chord(e) is not { } chord || !session.RunMacro(chord)) return false;
            Output.ScrollToEnd();
            return true;
        };
        Input.Page += Output.ScrollPage;
        Input.CopyOutput = () =>
        {
            if (!Output.HasSelection) return false;
            Output.Copy();
            return true;
        };
        Input.CompleteWord = prefix => session.Output.WordsMatching(prefix);
        Input.InputChanged += text =>
        {
            if (text.Length == 0)
            {
                inputCounter.Visibility = Visibility.Collapsed;
            }
            else
            {
                var chars = text.EnumerateRunes().Count();
                var bytes = System.Text.Encoding.UTF8.GetByteCount(text);
                inputCounter.Text = bytes == chars ? $"{chars} chars" : $"{chars} chars · {bytes} B";
                inputCounter.Visibility = Visibility.Visible;
            }
            UpdateStatusBarVisibility();
        };
        session.PasswordMode += Input.SetPasswordMode;
        session.SetInput += text =>
        {
            Input.Text = text;
            Input.FocusInput();
        };
        session.Changed += Refresh;
        Refresh();
        if (session.Info.Bool("has_map")) ShowMap(select: false);
        session.Attach(Handle);
        // Whenever this tab comes on screen, typing goes to the input.
        Loaded += (_, _) => Input.FocusInput();
        // Questions that arrived while this tab was hidden.
        Loaded += (_, _) => ShowWebViewPrompts();
    }

    /// <summary>The output keeps the world's own colours; a rounded card sets it apart from the window.</summary>
    private static Border Card(UIElement child) => new()
    {
        CornerRadius = new CornerRadius(8),
        BorderThickness = new Thickness(1),
        BorderBrush = Form.Brush("CardStrokeColorDefaultBrush"),
        Background = new SolidColorBrush(AppState.Background),
        Child = child,
    };

    /// <summary>Picks up what may have changed in the session or the config.</summary>
    private void Refresh()
    {
        var settings = AppState.Settings;
        var font = Session.Font;
        if (!Session.Dropped) dismissed = false;
        dropped.Message = Session.DropReason ?? "The connection was closed.";
        dropped.IsOpen = Session.Dropped && !dismissed;
        status.Text = Session.StatusText;
        status.Visibility = Session.StatusText.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        mcpBadge.Visibility = Session.State == ConnectionState.Connected && Session.McpActive ? Visibility.Visible : Visibility.Collapsed;
        logBadge.Visibility = Session.Logging ? Visibility.Visible : Visibility.Collapsed;
        UpdateStatusBarVisibility();
        Output.Font = font;
        foreach (var spawn in spawnViews) spawn.Font = font;
        Input.Font = font;
        Input.Spellcheck = settings.Bool("spellcheck");
        Input.HistorySize = settings.Int("input_history_size");
        Input.HistoryWorldName = HistoryKey;
        Input.HistoryCompletion = settings.Bool("history_completion");
    }

    private void UpdateStatusBarVisibility()
    {
        var any = mcpBadge.Visibility == Visibility.Visible
            || logBadge.Visibility == Visibility.Visible
            || status.Visibility == Visibility.Visible
            || inputCounter.Visibility == Visibility.Visible;
        statusBar.Visibility = any ? Visibility.Visible : Visibility.Collapsed;
    }

    /// <summary>Closes the windows that belong to this session. The session itself is the caller's to close.</summary>
    public void Shut()
    {
        foreach (var pane in webPanes.Values.ToList()) pane.Shut();
        webPanes.Clear();
        foreach (var editor in allEditors.ToList()) editor.Discard();
        allEditors.Clear();
        editors.Clear();
        agent?.Shut();
        agent = null;
    }

    // MARK: The side dock

    private TabViewItem ShowPanel(string id, string title, string glyph, Func<UIElement> make, bool select, bool closable = false)
    {
        if (!panels.TryGetValue(id, out var tab))
        {
            tab = new TabViewItem { Header = title, Tag = id, IsClosable = closable, IconSource = new FontIconSource { Glyph = glyph }, Content = make() };
            panels[id] = tab;
            dock.TabItems.Add(tab);
        }
        if (select || dock.SelectedItem is null) dock.SelectedItem = tab;
        if (select || !dockHidden) OpenDock();
        return tab;
    }

    private void OpenDock()
    {
        dockHidden = false;
        if (dock.Visibility == Visibility.Visible) return;
        dock.Visibility = splitter.Visibility = Visibility.Visible;
        dockColumn.Width = new GridLength(dockWidth);
        dockColumn.MinWidth = 180;
    }

    private void CloseDock()
    {
        if (dock.Visibility == Visibility.Collapsed) return;
        dockWidth = Math.Max(180, dockColumn.ActualWidth);
        dockColumn.MinWidth = 0;
        dockColumn.Width = new GridLength(0);
        dock.Visibility = splitter.Visibility = Visibility.Collapsed;
    }

    /// <summary>Shows or hides the dock.</summary>
    public void ToggleDock()
    {
        if (dock.TabItems.Count == 0)
        {
            Session.Output.Notice("The side dock is empty: it shows the map, and the panes and windows the world sends.");
        }
        else if (dock.Visibility == Visibility.Visible)
        {
            dockHidden = true;
            CloseDock();
            Input.FocusInput();
        }
        else OpenDock();
    }

    /// <summary>The dock's next (1) or previous (-1) tab, showing the dock if it's hidden.</summary>
    public void StepPanel(int by)
    {
        var count = dock.TabItems.Count;
        if (count == 0)
        {
            ToggleDock();
            return;
        }
        if (dock.Visibility == Visibility.Collapsed) OpenDock();
        else dock.SelectedIndex = (Math.Max(dock.SelectedIndex, 0) + by + count) % count;
    }

    private void RemovePanel(string id)
    {
        if (!panels.Remove(id, out var tab)) return;
        dock.TabItems.Remove(tab);
        if (dock.TabItems.Count == 0) CloseDock();
    }

    public void ShowMap(bool select)
    {
        var tab = ShowPanel("map", "Map", "", () => new MapView(Session), select);
        (tab.Content as MapView)?.Reload();
    }

#if DEBUG
    internal string MapDebug => panels.TryGetValue("map", out var tab) && tab.Content is MapView map ? map.Debug : "no map";
#endif

    // MARK: What the engine says

    private void Handle(JsonNode? o)
    {
        switch (o.Str("t"))
        {
            case "report":
            case "spawn":
                var name = o.Str("name");
                ShowPanel($"spawn:{name}", name, "", () =>
                {
                    var view = new OutputView(Session.Spawns[name], Session.Font);
                    view.LinkClicked += Session.FollowLink;
                    view.TypingStarted += Input.FocusInput;
                    spawnViews.Add(view);
                    return new Border { Background = new SolidColorBrush(AppState.Background), Child = view };
                }, select: o.Str("t") == "report");
                break;
            case "stats":
                var pane = o.Str("pane");
                if (o.IsNull("data")) RemovePanel($"stats:{pane}");
                else (ShowPanel($"stats:{pane}", pane, "", () => new StatsPane(), select: false).Content as StatsPane)?.Update(o.Get("data"));
                break;
            case "tilemap":
                var map = o.Str("name");
                var isNew = !panels.ContainsKey($"tilemap:{map}");
                (ShowPanel($"tilemap:{map}", map, "", () => new TilemapView(Session.Output.Notice), select: isNew).Content as TilemapView)?.Update(o.Get("map"));
                break;
            case "map_changed":
                if (panels.TryGetValue("map", out var existing)) (existing.Content as MapView)?.Reload();
                else if (Session.Map().Arr("rooms").Count > 0) ShowMap(select: false);
                break;
            case "show_map": ShowMap(select: true); break;
            case "open_puppet":
                var puppet = o.Str("name");
                if (!puppets.TryGetValue(puppet, out var view))
                {
                    puppets[puppet] = view = new PuppetView(Session, puppet, Session.Puppets[puppet]);
                    TabRequested?.Invoke(puppet, view, o.Bool("focus"));
                }
                else if (o.Bool("focus")) TabFocusRequested?.Invoke(view);
                break;
            case "edit": OpenEditor(o.Get("request")); break;
            case "compile_error":
                if (editors.TryGetValue(o.Str("reference"), out var editor)) editor.AddError(o.Int("line"), o.Str("message"));
                break;
            case "webview": WebView(o.Get("command") ?? new JsonObject()); break;
            case "agent_start":
                agent?.Shut();
                RemovePanel("agent");
                var started = new AgentPane(Session, o.Str("name"), o.Str("token"));
                agent = started;
                ShowPanel("agent", $"✦ {started.AgentName}", "\uE756", () => started, select: true, closable: true);
                started.FocusTerminal();
                break;
            case "agent_output": agent?.Write(o.Str("data")); break;
            case "agent_focus":
                if (agent is not null && panels.TryGetValue("agent", out var agentTab))
                {
                    dock.SelectedItem = agentTab;
                    agent.FocusTerminal();
                }
                break;
            case "agent_exited":
                var exitToken = o.OptStr("token");
                if (agent is not null && (exitToken is null || agent.Token == exitToken) && panels.TryGetValue("agent", out var exitedTab))
                {
                    exitedTab.Header = $"✦ {agent.AgentName} (exited)";
                }
                break;
            case "agent_stop":
                var stopToken = o.OptStr("token");
                if (agent is not null && (stopToken is null || agent.Token == stopToken))
                {
                    RemovePanel("agent");
                    agent.Shut();
                    agent = null;
                }
                break;
            case "display": ToPages(Json.Args(("type", "display"), ("text", o.Get("text")))); break;
            case "gmcp": ToPages(Json.Args(("type", "gmcp"), ("package", o.Get("package")), ("data", o.Get("data")))); break;
            case "received": ToPages(Json.Args(("type", "receive"), ("text", o.Get("text")))); break;
            case "sent": ToPages(Json.Args(("type", "send"), ("text", o.Get("text")))); break;
        }
    }

    // MARK: Puppets

    private readonly Dictionary<string, PuppetView> puppets = [];

    /// <summary>The user closed a puppet's tab.</summary>
    public void PuppetClosed(UIElement view)
    {
        foreach (var (name, puppet) in puppets.ToList())
        {
            if (!ReferenceEquals(puppet, view)) continue;
            puppet.Detach();
            puppets.Remove(name);
            Session.PuppetClosed(name);
        }
    }

    // MARK: Editors

    private void OpenEditor(JsonNode? request)
    {
        if (request is null) return;
        var reference = request.Str("reference");
        // The server sending the same program again reuses its editor.
        if (request.Str("kind") != "local" && editors.TryGetValue(reference, out var existing))
        {
            existing.Reload(request);
            return;
        }
        Open(new CodeEditorWindow(Session, request));
    }

    private void Open(CodeEditorWindow editor)
    {
        var reference = editor.Reference;
        editors[reference] = editor;
        allEditors.Add(editor);
        editor.Closed += (_, _) =>
        {
            allEditors.Remove(editor);
            if (editors.TryGetValue(reference, out var current) && ReferenceEquals(current, editor)) editors.Remove(reference);
        };
        editor.Activate();
    }

    /// <summary>Brings forward the editors whose text hasn't been sent, which closing this
    /// session would lose. True if there were any.</summary>
    public bool ShowUnsentEditors()
    {
        var unsent = allEditors.Where(e => e.Modified).ToList();
        foreach (var editor in unsent) editor.Activate();
        if (unsent.Count > 0) Session.Output.Notice("Send or close the programs you’re editing first.");
        return unsent.Count > 0;
    }

    /// <summary>Opens the last program sent from an editor again, at the first error the server
    /// found in it.</summary>
    public void ReopenEditor()
    {
        if (Session.LastEdit is not { } last)
        {
            Session.Output.Notice("Nothing to reopen: no program has been edited here yet.");
            return;
        }
        if (editors.TryGetValue(last.Request.Str("reference"), out var open)) open.Reopen(last.Error?.Line);
        else Open(new CodeEditorWindow(Session, last.Request, last.Error));
    }

    // MARK: Web views

    private void ToPages(JsonNode message)
    {
        foreach (var pane in webPanes.Values) pane.Deliver(message);
    }

    private void WebView(JsonNode command)
    {
        var id = command.Str("id");
        if (command.Str("op") == "close")
        {
            CloseWebView(id);
            return;
        }
        if (!command.Bool("from_server"))
        {
            OpenWebView(command);
            return;
        }
        var world = AppState.World(Session.WorldName);
        if (world is null) AskWebView(command, canRemember: false);
        // Not asked yet.
        else if (world.IsNull("allow_webviews")) AskWebView(command, canRemember: true);
        else if (world.Bool("allow_webviews")) OpenWebView(command);
        else Session.Output.Notice("Blocked a web view from the server (web views are off for this world).");
    }

    private readonly Queue<(JsonNode command, bool canRemember)> webViewPrompts = [];
    private bool askingWebView;

    private void AskWebView(JsonNode command, bool canRemember)
    {
        // A server can ask as often as it likes; the questions don't pile up.
        if (webViewPrompts.Count >= 4)
        {
            Session.Output.Notice("Blocked a web view from the server (it has asked for several at once).");
            return;
        }
        webViewPrompts.Enqueue((command, canRemember));
        ShowWebViewPrompts();
    }

    private async void ShowWebViewPrompts()
    {
        if (askingWebView) return;
        askingWebView = true;
        try
        {
            while (webViewPrompts.Count > 0)
            {
                if (Session.IsClosed) return;
                // A tab that isn't showing has nowhere to ask: the question waits until it is.
                if (XamlRoot is null) return;
                var (next, remember) = webViewPrompts.Dequeue();
                var target = next.OptStr("url") ?? "a page it sent";
                var text = new TextBlock { Text = $"{Session.Title} wants to open {target} inside Familiar. Pages it opens can send commands and read the output, like a script.", TextWrapping = TextWrapping.Wrap };
                var dialog = Form.Dialog(XamlRoot, "Open a Web View?", text, "Allow Once", "Block");
                if (remember) dialog.SecondaryButtonText = "Always Allow";
                ContentDialogResult answer;
                try
                {
                    answer = await Form.Show(dialog);
                }
                catch (Exception e)
                {
                    System.Diagnostics.Debug.WriteLine($"Familiar: web view prompt failed: {e.Message}");
                    Session.Output.Notice("Blocked a web view from the server (there was no way to ask about it just then).");
                    continue;
                }
                if (Session.IsClosed) return;
                if (answer == ContentDialogResult.Secondary)
                {
                    var name = Session.WorldName;
                    AppState.Update(config =>
                    {
                        if (config.Arr("world").FirstOrDefault(w => w.Str("name") == name) is JsonObject saved) saved["allow_webviews"] = true;
                    });
                }
                if (answer is ContentDialogResult.Primary or ContentDialogResult.Secondary) OpenWebView(next);
                else Session.Output.Notice("Blocked a web view from the server.");
            }
        }
        finally
        {
            askingWebView = false;
        }
    }

    private void OpenWebView(JsonNode command)
    {
        var id = command.Str("id");
        if (webPanes.TryGetValue(id, out var pane))
        {
            pane.Load(command);
            if (pane.Docked) dock.SelectedItem = panels.GetValueOrDefault($"web:{id}");
            else pane.Present();
            return;
        }
        webPanes[id] = pane = new WebPane(command, message => PageMessage(id, message));
        Session.HasPages = true;
        if (pane.Docked) ShowPanel($"web:{id}", id, "", () => pane, select: true, closable: true);
        else pane.OpenWindow(id, () => Forget(id));
    }

    private void Forget(string id)
    {
        webPanes.Remove(id);
        Session.HasPages = webPanes.Count > 0;
    }

    private void CloseWebView(string id)
    {
        if (!webPanes.TryGetValue(id, out var pane)) return;
        Forget(id);
        if (pane.Docked) RemovePanel($"web:{id}");
        pane.Shut();
    }

    /// <summary>A request from a page's script (see webview_bridge.js).</summary>
    private void PageMessage(string id, JsonNode message)
    {
        var text = message.Str("text");
        switch (message.Str("op"))
        {
            case "send": Session.Call("session.send_text", Json.Args(("text", text), ("aliases", message.Bool("aliases")))); break;
            case "gmcp": Session.Call("session.gmcp", Json.Args(("package", message.Str("package")), ("data", message.Get("data")))); break;
            case "receive": Session.Call("session.inject", Json.Args(("text", text))); break;
            case "display":
                try
                {
                    Session.Output.AppendLine(Core.CallAnywhere("ansi.parse", Json.Args(("text", text))));
                }
                catch (CoreException)
                {
                    // Nothing to show.
                }
                break;
            case "close": CloseWebView(id); break;
        }
    }
}
