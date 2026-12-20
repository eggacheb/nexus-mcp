export const FOLDER_PICKER_BUSY_PREFIX: string;

export class HttpStatusError extends Error {
  status: number;
  constructor(message: string, status: number);
}

export function parseStatusAndTextCore<T>(
  status: number,
  ok: boolean,
  text: string
): T;

export function isFolderPickerBusyErrorCore(err: unknown): boolean;
