/**
 * The icon an agent carries, by the kebab-case name the server stores (`ORG_ICONS`). Typed as a
 * record over the shared list, so an icon added there without a component here fails the build.
 */
import type { ElementType } from "react";
import {
  ArrowUpCircle, Bell, Bot, Brain, Bug, CalendarClock, ClipboardList, CloudUpload, Code, Database, FileText, FlaskConical,
  Gauge, GitBranch, GitMerge, GitPullRequest, Globe, Hash, Lightbulb, ListTodo, MessageCircle, MonitorSmartphone, Palette, Search,
  Send, ShieldCheck, Sparkles, Terminal, Ticket, UserRound, Users, Wrench, Zap,
} from "@/lib/icons";
import type { OrgIcon } from "../../../shared/org";

export const ORG_ICON_COMPONENTS: Record<OrgIcon, ElementType> = {
  bot: Bot,
  users: Users,
  "user-round": UserRound,
  brain: Brain,
  sparkles: Sparkles,
  zap: Zap,
  "git-pull-request": GitPullRequest,
  "git-branch": GitBranch,
  "git-merge": GitMerge,
  "arrow-up-circle": ArrowUpCircle,
  "cloud-upload": CloudUpload,
  bug: Bug,
  "flask-conical": FlaskConical,
  code: Code,
  terminal: Terminal,
  database: Database,
  wrench: Wrench,
  send: Send,
  "message-circle": MessageCircle,
  hash: Hash,
  bell: Bell,
  "calendar-clock": CalendarClock,
  "list-todo": ListTodo,
  "clipboard-list": ClipboardList,
  "file-text": FileText,
  search: Search,
  "shield-check": ShieldCheck,
  globe: Globe,
  palette: Palette,
  "monitor-smartphone": MonitorSmartphone,
  ticket: Ticket,
  lightbulb: Lightbulb,
  gauge: Gauge,
};

/** The component for a stored icon name; a name from a newer server falls back to the default bot. */
export const orgIconComponent = (name: string | null | undefined): ElementType =>
  (name ? (ORG_ICON_COMPONENTS as Record<string, ElementType | undefined>)[name] : undefined) ?? Bot;
