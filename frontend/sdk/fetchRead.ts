const RETRY_DELAY_MS = 1000

/**
 * 只用于读取：手机换网络时，进行中的请求会一起中断，等一秒再取一次。
 * 已取消的请求重发时会马上以 `AbortError` 结束，不会真的发出去。
 */
export async function fetchRead(send: () => Promise<Response>): Promise<Response> {
  try {
    return await send()
  } catch (error) {
    if (!(error instanceof TypeError)) throw error
    await new Promise(resolve => setTimeout(resolve, RETRY_DELAY_MS))
    return send()
  }
}
