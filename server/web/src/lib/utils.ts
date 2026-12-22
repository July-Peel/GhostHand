/**
 * 样式类名合并与通用工具函数模块（Pin-UI / shadcn 基础工具）。
 */
import { clsx, type ClassValue } from 'clsx'
import { twMerge } from 'tailwind-merge'

/**
 * 合并多个条件类名并自动消解 Tailwind CSS 冲突类。
 */
export function cn(...inputs: ClassValue[]): string {
  return twMerge(clsx(inputs))
}
