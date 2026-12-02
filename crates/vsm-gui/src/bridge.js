(() => {
  if (window.top !== window) return;

  const invoke = (command, method, args) => window.__TAURI__.core.invoke(command, { method, args });
  const methods = [
    "AddGitHubTool", "AdoptAll", "AdoptCustomTool", "AdoptDetected", "AdoptTool", "AdoptToolAll",
    "ApplyUpdate", "CancelDatabaseOperation", "CancelWorkspaceTask", "CheckUpdate", "ClearLogs",
    "ConfigureWorkspace", "CurrentDir", "DataDir", "DatabaseAdoptNative", "DatabaseConnection",
    "DatabaseEngines", "DatabaseList", "DatabaseLogs", "DatabaseNativeVersions", "DatabaseStart",
    "DatabaseStop", "DatabaseUse", "DetectSystem", "DetectTool", "DownloadNetwork", "EnsureCommand",
    "ExportLogs", "GetInstallRoot", "GetMirror", "GetProxy", "InitProjectEnvironment",
    "InspectToolPath", "InspectToolPathLabeled", "Install", "InstallLocation", "InstallLockedWorkspace",
    "InstallVerified", "LockWorkspace", "Logs", "MCPClients", "MCPConfig", "MCPConfigForClient",
    "PathInit", "PickDirectory", "PickProjectDir", "Platform", "ProjectDir", "ProjectEnvironment",
    "ReloadTools", "RemoteVersions", "RunWorkspaceTask", "SaveWorkspaceConfiguration", "SetGlobal",
    "SetInstallRoot", "SetLocal", "SetMirror", "SetProjectDir", "SetProxy", "Status", "ToolCatalog",
    "Tools", "TrustWorkspace", "Uninstall", "Version", "Workbench", "WorkspaceConfiguration",
  ];
  const App = Object.fromEntries(methods.map(method => [
    method, (...args) => invoke("app_call", method, args),
  ]));
  window.go = { main: { App } };

  const listeners = new Map();
  function on(name, callback, limit) {
    let remaining = limit;
    let cancelled = false;
    const cancel = () => {
      if (cancelled) return;
      cancelled = true;
      const active = listeners.get(name);
      active.delete(cancel);
      if (!active.size) listeners.delete(name);
      registration.then(unlisten => unlisten()).catch(console.error);
    };
    const registration = window.__TAURI__.event.listen(
      name,
      ({ payload }) => {
        if (cancelled) return;
        if (--remaining === 0) cancel();
        callback(payload);
      },
    );
    registration.catch(console.error);
    if (!listeners.has(name)) listeners.set(name, new Set());
    listeners.get(name).add(cancel);
    return cancel;
  }
  const off = (...names) => {
    for (const name of names) for (const cancel of listeners.get(name) || []) cancel();
  };
  const runtimeMethods = [
    "BrowserOpenURL", "Quit", "WindowCenter", "WindowHide", "WindowMaximise", "WindowMinimise",
    "WindowSetTitle", "WindowShow", "WindowToggleMaximise", "WindowUnmaximise", "WindowUnminimise",
  ];
  window.runtime = {
    EventsOn: (name, callback) => on(name, callback, Infinity),
    EventsOnce: (name, callback) => on(name, callback, 1),
    EventsOnMultiple: (name, callback, limit) => on(name, callback, limit < 1 ? Infinity : limit),
    EventsOff: off,
    EventsOffAll: () => off(...listeners.keys()),
    ...Object.fromEntries(runtimeMethods.map(method => [
      method, (...args) => invoke("runtime_call", method, args),
    ])),
  };
})();
