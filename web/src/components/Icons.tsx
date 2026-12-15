import React from "react";

interface IconProps {
  size?: number;
  className?: string;
}

const base = (size: number, className?: string): React.SVGProps<SVGSVGElement> => ({
  width: size,
  height: size,
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.65,
  strokeLinecap: "round",
  strokeLinejoin: "round",
  className,
  "aria-hidden": true,
});

/* ---------------- Pure Monochrome Outline Icons (SF Symbols / Apple Restraint) ---------------- */

export const IconFolder = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M3.5 7.5A2 2 0 0 1 5.5 5.5h4l1.7 1.8h7.3a2 2 0 0 1 2 2v7.2a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2v-9Z" />
  </svg>
);

export const IconFolderOpen = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M3.5 17.5V7.5a2 2 0 0 1 2-2h3.8l1.7 1.8h6.5a2 2 0 0 1 2 2v1.7" />
    <path d="M3.6 18a1.5 1.5 0 0 0 1.4.8h12.6a1.8 1.8 0 0 0 1.7-1.3l1.7-5.2a1.2 1.2 0 0 0-1.1-1.6H7.2a1.8 1.8 0 0 0-1.7 1.2L3.6 18Z" />
  </svg>
);

export const IconFolderShield = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M3.5 7.5A2 2 0 0 1 5.5 5.5h4l1.7 1.8h7.3a2 2 0 0 1 2 2v1.2" />
    <path d="M3.5 7.5v9a2 2 0 0 0 2 2h5.5" />
    <path d="M17.5 12.2 21 13.7v2.6c0 2.1-1.4 3.7-3.5 4.5-2.1-.8-3.5-2.4-3.5-4.5v-2.6l3.5-1.5Z" />
  </svg>
);

export const IconDevices = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="3" y="4.5" width="13.5" height="10" rx="2" />
    <path d="M7 18.5h5.5M9.75 14.5v4" />
    <rect x="16" y="9.5" width="5" height="9.5" rx="1.3" />
  </svg>
);

export const IconSessions = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 4.5c4.6 0 8.5 3.2 8.5 7.2 0 4-3.9 7.2-8.5 7.2-1.2 0-2.3-.2-3.3-.6L4 20l1.1-3.5a6.7 6.7 0 0 1-1.6-4.8c0-4 3.9-7.2 8.5-7.2Z" />
    <path d="M8.5 10.5h7M8.5 13.8h4.5" />
  </svg>
);

export const IconShield = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 3.5 4.5 6.6v5c0 4.6 3.2 8 7.5 9.1 4.3-1.1 7.5-4.5 7.5-9.1v-5L12 3.5Z" />
    <path d="m9.3 12.1 1.9 1.9 3.6-3.9" />
  </svg>
);

export const IconSliders = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M4 6.5h4M12 6.5h8M4 12h10M18 12h2M4 17.5h5M13 17.5h7" />
    <circle cx="10" cy="6.5" r="2" />
    <circle cx="16" cy="12" r="2" />
    <circle cx="11" cy="17.5" r="2" />
  </svg>
);

export const IconTerminal = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="3" y="4.5" width="18" height="15" rx="2.5" />
    <path d="m7.5 9.8 2.8 2.3-2.8 2.3M12.5 14.4h4" />
  </svg>
);

export const IconGlobe = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="12" cy="12" r="8.5" />
    <path d="M4 9.2h16M4 14.8h16" />
    <ellipse cx="12" cy="12" rx="4" ry="8.5" />
  </svg>
);

export const IconKey = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="8" cy="15.2" r="4" />
    <path d="m11 12.2 8.5-8.5M16.5 6.7 19 9.2M19 4.2l1.8 1.8" />
  </svg>
);

export const IconPlug = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M9 3.5v4.5M15 3.5v4.5M6.5 8h11v2.8a5.5 5.5 0 0 1-11 0V8ZM12 16.3v4.2" />
  </svg>
);

export const IconSun = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="12" cy="12" r="3.8" />
    <path d="M12 2.5v2M12 19.5v2M5 5l1.4 1.4M17.6 17.6 19 19M2.5 12h2M19.5 12h2M5 19l1.4-1.4M17.6 6.4 19 5" />
  </svg>
);

export const IconMoon = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M20 14.6A8 8 0 1 1 9.4 4a6.4 6.4 0 0 0 10.6 10.6Z" />
  </svg>
);

export const IconMonitor = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="3" y="4.5" width="18" height="11.5" rx="2" />
    <path d="M8.5 19.5h7M12 16v3.5" />
  </svg>
);

export const IconPlus = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 5v14M5 12h14" />
  </svg>
);

export const IconMinus = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M5 12h14" />
  </svg>
);

export const IconCopy = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="9" y="9" width="11" height="11" rx="2" />
    <path d="M5.5 15H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v.5" />
  </svg>
);

export const IconRefresh = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M20 11a8 8 0 0 0-14.2-4.6L3.5 9M4 13a8 8 0 0 0 14.2 4.6L20.5 15" />
    <path d="M3.5 4.5V9H8M20.5 19.5V15H16" />
  </svg>
);

export const IconPower = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 3.5v7.5M6.6 6.8a7.8 7.8 0 1 0 10.8 0" />
  </svg>
);

export const IconChevronDown = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="m6.5 9.2 5.5 5.6 5.5-5.6" />
  </svg>
);

export const IconCheck = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="m5.2 12.6 4.4 4.4L18.8 7.4" />
  </svg>
);

export const IconX = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M17.5 6.5 6.5 17.5M6.5 6.5l11 11" />
  </svg>
);

export const IconSearch = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="11" cy="11" r="6.8" />
    <path d="m19.5 19.5-3.6-3.6" />
  </svg>
);

export const IconEye = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M2.5 12S6 6 12 6s9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6Z" />
    <circle cx="12" cy="12" r="2.8" />
  </svg>
);

export const IconEyeOff = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M10.4 6.1A9.5 9.5 0 0 1 12 6c6 0 9.5 6 9.5 6a16 16 0 0 1-3.1 3.8M6.4 7.8A16 16 0 0 0 2.5 12s3.5 6 9.5 6c1.5 0 2.8-.4 4-1M3.5 3.5l17 17" />
  </svg>
);

export const IconTrash = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M4.2 7h15.6M9.2 7V4.8A1.5 1.5 0 0 1 10.7 3.3h2.6a1.5 1.5 0 0 1 1.5 1.5V7M6.7 7l.9 11.8a2 2 0 0 0 2 1.8h4.8a2 2 0 0 0 2-1.8L17.3 7" />
  </svg>
);

export const IconEdit = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12.5 20h7.5M16.2 3.8a2.1 2.1 0 0 1 3 3L7.5 18.5 3.8 19.5l1-3.7L16.2 3.8Z" />
  </svg>
);

export const IconDashboard = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="3.5" y="3.5" width="7" height="7" rx="1.6" />
    <rect x="13.5" y="3.5" width="7" height="7" rx="1.6" />
    <rect x="3.5" y="13.5" width="7" height="7" rx="1.6" />
    <rect x="13.5" y="13.5" width="7" height="7" rx="1.6" />
  </svg>
);

export const IconCompose = ({ size = 18, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M11 4.5H6a2 2 0 0 0-2 2v11.5a2 2 0 0 0 2 2h11.5a2 2 0 0 0 2-2v-5" />
    <path d="M18.2 3.8a1.9 1.9 0 0 1 2.7 2.7l-8.4 8.4-3.3.7.7-3.3 8.3-8.5Z" />
  </svg>
);

export const IconFolderPlus = ({ size = 18, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M3.5 7.5A2 2 0 0 1 5.5 5.5h4l1.7 1.8h7.3a2 2 0 0 1 2 2v7.2a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2v-9Z" />
    <path d="M12 10.8v4.8M9.6 13.2h4.8" />
  </svg>
);

export const IconFilter = ({ size = 18, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M4 6.5h16M7 12h10M10 17.5h4" />
  </svg>
);

export const IconMessage = ({ size = 18, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 4.5c4.4 0 8 3 8 6.8 0 3.8-3.6 6.8-8 6.8-1.1 0-2.2-.2-3.1-.5L4.5 19.2l1-3.1A6.4 6.4 0 0 1 4 11.3c0-3.8 3.6-6.8 8-6.8Z" />
  </svg>
);

export const IconPin = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="m14.8 4.2 5 5-2.1 2.1-1.3-.3-3.2 3.2.5 2.5-1.6 1.6-3.4-3.4-4.2 4.2m4.2-4.2-3.4-3.4 1.6-1.6 2.5.5 3.2-3.2-.3-1.3 2.1-2.1Z" />
  </svg>
);

export const IconArchive = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="3.5" y="4.5" width="17" height="3.8" rx="1.2" />
    <path d="M5.2 8.3v9.4a1.8 1.8 0 0 0 1.8 1.8h10a1.8 1.8 0 0 0 1.8-1.8V8.3" />
    <path d="M10 12.2h4" />
  </svg>
);

export const IconMoreHorizontal = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="5.5" cy="12" r="1.15" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.15" fill="currentColor" stroke="none" />
    <circle cx="18.5" cy="12" r="1.15" fill="currentColor" stroke="none" />
  </svg>
);

export const IconLink = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M10 13a4.5 4.5 0 0 0 6.4.4l2.3-2.3a4.5 4.5 0 0 0-6.4-6.4L11 6" />
    <path d="M14 11a4.5 4.5 0 0 0-6.4-.4l-2.3 2.3a4.5 4.5 0 0 0 6.4 6.4L13 18" />
  </svg>
);

export const IconExternalLink = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M14 4.5h5.5V10" />
    <path d="M19.5 4.5 11 13" />
    <path d="M10.5 6.5H6.8A2.3 2.3 0 0 0 4.5 8.8v8.4a2.3 2.3 0 0 0 2.3 2.3h8.4a2.3 2.3 0 0 0 2.3-2.3v-3.7" />
  </svg>
);

export const IconActivity = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M3 12h3.6l2.4-6.2 4.1 12.4 2.7-6.2H21" />
  </svg>
);

export const IconSubagent = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="6.5" cy="6.5" r="2.3" />
    <circle cx="17.5" cy="11.5" r="2.3" />
    <circle cx="17.5" cy="18.2" r="2.3" />
    <path d="M6.5 8.8v3.7a2.5 2.5 0 0 0 2.5 2.5h2.5" />
    <path d="M6.5 10.2c0 1.3 1.1 1.3 2.5 1.3h6.2" />
    <path d="M9 15c0 2.1 1.2 3.2 3.2 3.2h3" />
  </svg>
);

export const IconStop = ({ size = 15, className }: IconProps) => (
  <svg {...base(size, className)}>
    <rect x="6.2" y="6.2" width="11.6" height="11.6" rx="2.2" fill="currentColor" stroke="none" />
  </svg>
);

/* ---------------- Rounded Sidebar Quick-Nav Icons (新聊天 / 仪表盘 / 系统设置齿轮) ---------------- */

export const IconNavNewChat = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M11.5 4.3H8.2c-2.4 0-3.9 1.5-3.9 3.9v7.6c0 2.4 1.5 3.9 3.9 3.9h7.6c2.4 0 3.9-1.5 3.9-3.9v-3.3" />
    <path d="M16.5 4.5a2.12 2.12 0 0 1 3 3L13 14c-.45.45-1 .75-1.62.88L9.3 14.7l-.18-2.08c.13-.62.43-1.17.88-1.62L16.5 4.5Z" />
  </svg>
);

export const IconNavDashboard = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="12" cy="12" r="8.4" />
    <path d="M7.6 15.2a5.5 5.5 0 1 1 8.8 0" />
    <path d="m12 12.2 2.9-2.7" />
    <circle cx="12" cy="12.4" r="1.25" />
  </svg>
);

export const IconNavGear = ({ size = 17, className }: IconProps) => (
  <svg {...base(size, className)}>
    <circle cx="12" cy="12" r="3.1" />
    <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1.08-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1.08 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z" />
  </svg>
);

export const IconShieldAlert = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M12 3.4 4.5 6.5v5.1c0 4.6 3.2 8 7.5 9.1 4.3-1.1 7.5-4.5 7.5-9.1V6.5L12 3.4Z" />
    <path d="M12 8.4v4.1" />
    <circle cx="12" cy="15.5" r="0.85" fill="currentColor" stroke="none" />
  </svg>
);

export const IconDatabase = ({ size = 19, className }: IconProps) => (
  <svg {...base(size, className)}>
    <ellipse cx="12" cy="6" rx="7.5" ry="2.7" />
    <path d="M4.5 6v6c0 1.5 3.36 2.7 7.5 2.7s7.5-1.2 7.5-2.7V6" />
    <path d="M4.5 12v6c0 1.5 3.36 2.7 7.5 2.7s7.5-1.2 7.5-2.7v-6" />
  </svg>
);

export const IconHistory = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)} strokeWidth={1.75}>
    <path d="M3.6 12a8.4 8.4 0 1 0 2.35-5.85L3.6 8.5" />
    <path d="M3.6 4.1v4.4H8" />
    <path d="M12 7.6v4.6l3.1 1.9" />
  </svg>
);

export const IconArrowLeft = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M19 12H5.5M11 6.5 5.5 12l5.5 5.5" />
  </svg>
);

export const IconRestore = ({ size = 16, className }: IconProps) => (
  <svg {...base(size, className)}>
    <path d="M4 9.5h10.5a5 5 0 0 1 0 10H9" />
    <path d="M8 5.5 4 9.5l4 4" />
  </svg>
);

export const IconNexusLogo = ({
  size = 18,
  className,
}: IconProps & { theme?: "light" | "dark" }) => (
  <svg {...base(size, className)} strokeWidth={2.25}>
    <path d="M6.8 8.2 11.4 12l-4.6 3.8" />
    <path d="M13.2 15.8h4" opacity={0.84} />
  </svg>
);
