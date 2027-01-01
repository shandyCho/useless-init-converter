//! The settings that are translated, per section; the report lists a unit's
//! others as ignored.

use super::*;

const UNIT_KEYS: &[&str] = &[
    "Description",
    "Documentation",
    "Requires",
    "Requisite",
    "Wants",
    "BindsTo",
    "PartOf",
    "Upholds",
    "Before",
    "After",
    "DefaultDependencies",
    "RefuseManualStart",
    "RefuseManualStop",
    "AllowIsolate",
    "IgnoreOnIsolate",
    "StopWhenUnneeded",
    "StartLimitIntervalSec",
    "StartLimitBurst",
    "SourcePath",
    "Conflicts",
    "OnFailure",
    "OnSuccess",
    "SuccessAction",
    "FailureAction",
    "RequiresMountsFor",
    "OnFailureJobMode",
];

const TIMER_KEYS: &[&str] = &[
    "OnCalendar",
    "OnActiveSec",
    "OnBootSec",
    "OnStartupSec",
    "OnUnitActiveSec",
    "OnUnitInactiveSec",
    "Unit",
    "Persistent",
    "RandomizedDelaySec",
    "FixedRandomDelay",
    "AccuracySec",
    "RemainAfterElapse",
    "WakeSystem",
    "OnClockChange",
    "OnTimezoneChange",
];

const PATH_KEYS: &[&str] = &[
    "PathExists",
    "PathExistsGlob",
    "PathChanged",
    "PathModified",
    "DirectoryNotEmpty",
    "Unit",
    "MakeDirectory",
    "DirectoryMode",
    "TriggerLimitBurst",
    "TriggerLimitIntervalSec",
];
/// Without TimeoutSec=: s6-rc would stop what comes after a mount that
/// exceeds it, so the limit stays that of every oneshot.
const MOUNT_KEYS: &[&str] = &[
    "What",
    "Where",
    "Type",
    "Options",
    "SloppyOptions",
    "LazyUnmount",
    "ForceUnmount",
    "DirectoryMode",
    "ReadWriteOnly",
];
const SWAP_KEYS: &[&str] = &["What", "Priority", "Options"];
/// What the runner acts on (see socket::bind_all).
const SOCKET_KEYS: &[&str] = &[
    "Accept",
    "ListenStream",
    "ListenDatagram",
    "ListenSequentialPacket",
    "ListenFIFO",
    "ListenSpecial",
    "Writable",
    "FileDescriptorName",
    "BindToDevice",
    "BindIPv6Only",
    "FreeBind",
    "ReusePort",
    "KeepAlive",
    "NoDelay",
    "Service",
    "SocketMode",
    "SocketUser",
    "SocketGroup",
    "DirectoryMode",
    "RemoveOnStop",
    "Backlog",
    "MaxConnections",
    "MaxConnectionsPerSource",
    "PassCredentials",
    "PassSecurity",
    "ReceiveBuffer",
    "SendBuffer",
    "Symlinks",
];

const SERVICE_KEYS: &[&str] = &[
    "Type",
    "RemainAfterExit",
    "GuessMainPID",
    "PIDFile",
    "BusName",
    "ExecStart",
    "ExecStartPre",
    "ExecStartPost",
    "ExecCondition",
    "ExecReload",
    "ExecStop",
    "ExecStopPost",
    "RestartSec",
    "TimeoutStartSec",
    "TimeoutStopSec",
    "TimeoutSec",
    "Restart",
    "SuccessExitStatus",
    "RestartPreventExitStatus",
    "RestartForceExitStatus",
    "NotifyAccess",
    "Sockets",
    "KillMode",
    "KillSignal",
    "ReloadSignal",
    "SendSIGKILL",
    "User",
    "Group",
    "SupplementaryGroups",
    "DynamicUser",
    "WorkingDirectory",
    "RootDirectory",
    "UMask",
    "Nice",
    "OOMScoreAdjust",
    "Environment",
    "EnvironmentFile",
    "PassEnvironment",
    "UnsetEnvironment",
    "StandardInput",
    "StandardOutput",
    "StandardError",
    "TTYPath",
    "TTYReset",
    "TTYVHangup",
    "TTYVTDisallocate",
    "SyslogIdentifier",
    "SyslogFacility",
    "SyslogLevel",
    "RuntimeDirectory",
    "StateDirectory",
    "CacheDirectory",
    "LogsDirectory",
    "ConfigurationDirectory",
    "RuntimeDirectoryMode",
    "StateDirectoryMode",
    "CacheDirectoryMode",
    "LogsDirectoryMode",
    "ConfigurationDirectoryMode",
    "RuntimeDirectoryPreserve",
    "PrivateTmp",
    "ProtectSystem",
    "ProtectHome",
    "ReadWritePaths",
    "ReadOnlyPaths",
    "InaccessiblePaths",
    "NoNewPrivileges",
    "CapabilityBoundingSet",
    "AmbientCapabilities",
    "Slice",
    "MemoryMax",
    "MemoryHigh",
    "MemoryLimit",
    "CPUQuota",
    "CPUWeight",
    "TasksMax",
    "IOWeight",
    "IgnoreSIGPIPE",
    "StartLimitIntervalSec",
    "StartLimitBurst",
    "UtmpIdentifier",
    "UtmpMode",
    "Delegate",
    "RestartMode",
    "PAMName",
    "DelegateSubgroup",
    "LimitCPU",
    "LimitFSIZE",
    "LimitDATA",
    "LimitSTACK",
    "LimitCORE",
    "LimitRSS",
    "LimitNOFILE",
    "LimitAS",
    "LimitNPROC",
    "LimitMEMLOCK",
    "LimitLOCKS",
    "LimitSIGPENDING",
    "LimitMSGQUEUE",
    "LimitNICE",
    "LimitRTPRIO",
    "LimitRTTIME",
    "SendSIGHUP",
    "TimeoutAbortSec",
    "FileDescriptorStoreMax",
    "SystemCallFilter",
    "SystemCallErrorNumber",
    "SystemCallArchitectures",
    "RestrictAddressFamilies",
    "RestrictNamespaces",
    "MemoryDenyWriteExecute",
    "LockPersonality",
    "RestrictRealtime",
    "RestrictSUIDSGID",
    "ProtectClock",
    "ProtectKernelModules",
    "ProtectKernelLogs",
    "ProtectKernelTunables",
    "ProtectControlGroups",
    "ProtectHostname",
    "ProtectProc",
    "ProcSubset",
    "PrivateDevices",
    "PrivateNetwork",
    "PrivateIPC",
    "PrivateMounts",
    "PrivateUsers",
    "DevicePolicy",
    "DeviceAllow",
    "IPAddressAllow",
    "IPAddressDeny",
    "MemoryPressureWatch",
    "MemoryPressureThresholdSec",
];

/// With RootDirectory=, what protects paths protects the host's: the
/// service's root is a directory like any other to it.
fn outside_root(unit: &Unit) -> Option<String> {
    unit.get("Service", "RootDirectory")?;
    let on = |k: &&str| {
        unit.get("Service", k)
            .is_some_and(|v| uinitconverter_base::unit::parse_bool(&v) != Some(false))
    };
    let paths = |k: &&str| {
        let words = unit.get_words("Service", k);
        words
            .iter()
            .any(|w| w.trim_start_matches('-').starts_with('+'))
    };
    let mut keys: Vec<&str> = [
        "ProtectSystem",
        "ProtectHome",
        "PrivateTmp",
        "PrivateDevices",
        "ProtectKernelTunables",
    ]
    .into_iter()
    .filter(on)
    .collect();
    keys.extend(
        [
            "ReadWritePaths",
            "ReadOnlyPaths",
            "InaccessiblePaths",
            "BindPaths",
            "BindReadOnlyPaths",
            "TemporaryFileSystem",
        ]
        .iter()
        .filter(|k| paths(k)),
    );
    (!keys.is_empty()).then(|| {
        format!(
            "RootDirectory=: {}= not applied inside it, only to the host's paths",
            keys.join("=, ")
        )
    })
}

/// Warnings for what the unit sets and uinitconverter doesn't act on.
pub(super) fn ignored_settings(unit: &Unit) -> Vec<String> {
    let mut warnings = Vec::new();
    for key in unit.file.keys_in("Unit") {
        if !UNIT_KEYS.contains(&key) && !key.starts_with("Condition") && !key.starts_with("Assert")
        {
            warnings.push(format!("[Unit] {key}= is ignored"));
        }
    }
    for key in unit.file.keys_in("Service") {
        if !SERVICE_KEYS.contains(&key) {
            warnings.push(format!("[Service] {key}= is ignored"));
        }
    }
    for key in unit.file.keys_in("Timer") {
        if !TIMER_KEYS.contains(&key) {
            warnings.push(format!("[Timer] {key}= is ignored"));
        }
    }
    for (sec, known) in [
        ("Path", PATH_KEYS),
        ("Mount", MOUNT_KEYS),
        ("Swap", SWAP_KEYS),
        ("Socket", SOCKET_KEYS),
    ] {
        for key in unit.file.keys_in(sec) {
            if !known.contains(&key) {
                warnings.push(format!("[{sec}] {key}= is ignored"));
            }
        }
    }
    for (raw, spec) in uinitconverter_base::timerspec::calendars(unit) {
        if spec.is_none() {
            warnings.push(format!("OnCalendar={raw} cannot be parsed"));
        }
    }
    for sec in unit.file.sections() {
        if ![
            "Unit", "Service", "Timer", "Path", "Mount", "Swap", "Socket", "Install",
        ]
        .contains(&sec)
            && !sec.starts_with("X-")
        {
            warnings.push(format!("[{sec}] section is ignored"));
        }
    }
    let ty = unit.get("Service", "Type").unwrap_or_default();
    if ty == "forking" && unit.get("Service", "PIDFile").is_none() {
        warnings.push("Type=forking without PIDFile=: main PID is guessed".into());
    }
    if matches!(ty.as_str(), "forking" | "oneshot") && unit.get("Service", "PAMName").is_some() {
        warnings.push(format!(
            "PAMName= has no effect with Type={ty}: no account check, no session"
        ));
    }
    warnings.extend(outside_root(unit));
    warnings
}
