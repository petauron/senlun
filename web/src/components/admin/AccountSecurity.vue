<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue'
import { Icon } from '@iconify/vue'
import { computed, nextTick, ref } from 'vue'
import { useRouter } from 'vue-router'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { useAdminAction } from '@/composables/useAdminAction'
import { useAuthStore } from '@/stores/auth'
import { focusAndRevealElement } from '@/utils/adminEditing'
import { getSharedApi } from '@/utils/api'
import { destroyInitManager } from '@/utils/init'

type SecurityFlow = 'password' | 'totp-setup' | 'totp-disable'

const auth = useAuthStore()
const router = useRouter()
const activeFlow = ref<SecurityFlow | null>(null)
const overviewHeadingRef = ref<HTMLElement | null>(null)
const passwordTriggerRef = ref<HTMLElement | null>(null)
const totpTriggerRef = ref<HTMLElement | null>(null)
const flowHeadingRef = ref<HTMLElement | null>(null)
const currentPassword = ref('')
const newPassword = ref('')
const code = ref('')
const totpPassword = ref('')
const totpCode = ref('')
const pendingTotp = ref<{ secret: string, otpauth_url: string, expires_in: number } | null>(null)
const confirm = ref<'password' | 'disable' | null>(null)
const securityAction = useAdminAction()
const { busy, error } = securityAction

function resolveElement(el: Element | ComponentPublicInstance | null): HTMLElement | null {
  if (el instanceof HTMLElement)
    return el
  if (el && '$el' in el && el.$el instanceof HTMLElement)
    return el.$el
  return null
}

function setPasswordTriggerRef(el: Element | ComponentPublicInstance | null): void {
  passwordTriggerRef.value = resolveElement(el)
}

function setTotpTriggerRef(el: Element | ComponentPublicInstance | null): void {
  totpTriggerRef.value = resolveElement(el)
}

const flowTitle = computed(() => {
  if (activeFlow.value === 'password')
    return '修改登录密码'
  if (activeFlow.value === 'totp-disable')
    return '关闭两步验证'
  return '设置两步验证'
})

function resetFlowInputs(): void {
  currentPassword.value = ''
  newPassword.value = ''
  code.value = ''
  totpPassword.value = ''
  totpCode.value = ''
  pendingTotp.value = null
  confirm.value = null
}

function openFlow(flow: SecurityFlow): void {
  if (busy.value)
    return
  resetFlowInputs()
  securityAction.clearFeedback()
  activeFlow.value = flow
  void nextTick(() => flowHeadingRef.value?.focus({ preventScroll: true }))
}

function closeFlow(): void {
  if (busy.value)
    return
  const previousFlow = activeFlow.value
  resetFlowInputs()
  securityAction.clearFeedback()
  activeFlow.value = null
  void nextTick(() => {
    const target = previousFlow === 'password'
      ? passwordTriggerRef.value
      : totpTriggerRef.value
    if (target?.isConnected && !(target instanceof HTMLButtonElement && target.disabled)) {
      focusAndRevealElement(target)
      return
    }
    focusAndRevealElement(overviewHeadingRef.value)
  })
}

function cancelPendingTotp(): void {
  if (busy.value)
    return
  pendingTotp.value = null
  totpCode.value = ''
  void nextTick(() => flowHeadingRef.value?.focus({ preventScroll: true }))
}

async function signInAgain(): Promise<void> {
  resetFlowInputs()
  activeFlow.value = null
  destroyInitManager()
  auth.clear()
  await router.replace({
    name: 'login',
    query: { redirect: '/admin?section=security' },
  })
}

async function setupTotp(): Promise<void> {
  await securityAction.run(async () => {
    pendingTotp.value = await getSharedApi().post('auth/totp/setup', { password: totpPassword.value })
    totpPassword.value = ''
  }, '')
}

async function enableTotp(): Promise<void> {
  await securityAction.run(async () => {
    await getSharedApi().post('auth/totp/enable', { code: totpCode.value })
    await signInAgain()
  }, '')
}

async function execute(): Promise<void> {
  await securityAction.run(async () => {
    if (confirm.value === 'password')
      await getSharedApi().post('auth/password', { current_password: currentPassword.value, new_password: newPassword.value, code: code.value || undefined })
    else
      await getSharedApi().post('auth/totp/disable', { password: totpPassword.value, code: totpCode.value })
    confirm.value = null
    await signInAgain()
  }, '')
}
</script>

<template>
  <section aria-labelledby="security-title" class="space-y-4">
    <template v-if="activeFlow === null">
      <h2 id="security-title" ref="overviewHeadingRef" tabindex="-1" class="text-lg font-semibold tracking-tight outline-none">
        账号安全
      </h2>

      <div class="divide-y divide-border/70 rounded-xl border border-border/80 bg-card text-card-foreground shadow-2xs">
        <div class="flex flex-wrap items-center justify-between gap-3 px-4 py-4">
          <div class="min-w-0 flex-1 space-y-1">
            <h3 class="text-sm font-semibold text-foreground">
              登录密码
            </h3>
            <p class="text-xs leading-relaxed text-muted-foreground">
              保留密码管理器自动填充支持；修改密码后将注销全部会话，需重新登录。
            </p>
          </div>
          <Button :ref="setPasswordTriggerRef" type="button" variant="outline" class="min-h-11 shrink-0" :disabled="busy" @click="openFlow('password')">
            修改密码
          </Button>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-3 px-4 py-4">
          <div class="min-w-0 flex-1 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <h3 class="text-sm font-semibold text-foreground">
                两步验证（TOTP）
              </h3>
              <span
                class="inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium"
                :class="auth.status?.totp_enabled
                  ? 'bg-emerald-500/12 text-emerald-800 dark:bg-emerald-500/15 dark:text-emerald-300'
                  : 'bg-muted text-muted-foreground'"
              >
                <span
                  class="size-1.5 rounded-full"
                  :class="auth.status?.totp_enabled ? 'bg-emerald-600 dark:bg-emerald-400' : 'bg-muted-foreground/60'"
                  aria-hidden="true"
                />
                {{ auth.status?.totp_enabled ? '已启用' : '未启用' }}
              </span>
            </div>
            <p class="text-xs leading-relaxed text-muted-foreground">
              支持 TOTP 身份验证器；启用或关闭均需当前密码核验，验证码仅单次有效。
            </p>
          </div>
          <Button
            v-if="auth.status?.totp_enabled"
            :ref="setTotpTriggerRef"
            type="button"
            variant="outline"
            class="min-h-11 shrink-0"
            :disabled="busy"
            @click="openFlow('totp-disable')"
          >
            关闭两步验证
          </Button>
          <Button
            v-else
            :ref="setTotpTriggerRef"
            type="button"
            variant="outline"
            class="min-h-11 shrink-0"
            :disabled="busy"
            @click="openFlow('totp-setup')"
          >
            设置两步验证
          </Button>
        </div>
      </div>

      <p class="text-xs leading-relaxed text-muted-foreground">
        点击任一操作后独立展开该项表单，避免改密与两步验证混排误填；启用两步验证后，修改密码与关闭验证均需同时提供六位验证码。
      </p>
    </template>

    <div v-else class="space-y-3">
      <Button
        type="button"
        variant="ghost"
        class="-ml-2 min-h-10 px-2 text-emerald-800 hover:text-emerald-900 dark:text-emerald-300 dark:hover:text-emerald-200"
        :disabled="busy"
        @click="closeFlow"
      >
        <Icon icon="lucide:arrow-left" class="size-4" aria-hidden="true" />
        返回账号安全
      </Button>

      <h2 id="security-title" ref="flowHeadingRef" tabindex="-1" class="text-lg font-semibold tracking-tight outline-none">
        {{ flowTitle }}
      </h2>

      <p v-if="error && confirm === null" role="alert" class="max-w-lg rounded-xl border border-destructive/40 bg-card p-3 text-sm text-destructive">
        {{ error }}
      </p>

      <div class="max-w-lg rounded-xl border border-border/80 bg-card p-5 text-card-foreground shadow-2xs">
        <form v-if="activeFlow === 'password'" class="space-y-4" @submit.prevent="confirm = 'password'">
          <fieldset :disabled="busy" class="m-0 space-y-4 border-0 p-0">
            <legend class="sr-only">
              修改登录密码
            </legend>
            <input :value="auth.status?.username" type="text" name="username" autocomplete="username" class="sr-only" tabindex="-1" aria-label="用户名" readonly>
            <label class="grid gap-1.5 text-sm">当前密码<Input v-model="currentPassword" class="h-11" type="password" autocomplete="current-password" required /></label>
            <label class="grid gap-1.5 text-sm">新密码<Input v-model="newPassword" class="h-11" type="password" autocomplete="new-password" required /></label>
            <label v-if="auth.status?.totp_enabled" class="grid gap-1.5 text-sm">两步验证码<Input v-model="code" class="h-11" autocomplete="one-time-code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" required /></label>
          </fieldset>
          <div class="space-y-1 rounded-lg border border-amber-500/40 bg-amber-50/70 px-3.5 py-3 text-xs text-amber-950 dark:bg-amber-500/10 dark:text-amber-200">
            <p class="font-semibold">
              会话影响提示
            </p>
            <p class="leading-relaxed">
              修改密码后所有会话都会注销，请确保已保存新密码并重新登录。
            </p>
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3.5">
            <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="closeFlow">
              取消
            </Button>
            <Button type="submit" class="min-h-11" :disabled="busy">
              修改密码
            </Button>
          </div>
        </form>

        <form v-else-if="activeFlow === 'totp-setup' && !pendingTotp" class="space-y-4" @submit.prevent="setupTotp">
          <fieldset :disabled="busy" class="m-0 space-y-4 border-0 p-0">
            <legend class="sr-only">
              核验当前密码并开始设置两步验证
            </legend>
            <input :value="auth.status?.username" type="text" name="username" autocomplete="username" class="sr-only" tabindex="-1" aria-label="用户名" readonly>
            <label class="grid gap-1.5 text-sm">确认当前密码<Input v-model="totpPassword" class="h-11" type="password" autocomplete="current-password" placeholder="输入当前登录密码" required /></label>
          </fieldset>
          <p class="text-xs leading-relaxed text-muted-foreground">
            使用支持 TOTP 的身份验证器。下一步由服务端返回密钥，将其添加到验证器并输入六位验证码确认；密钥不会发送给任何二维码服务，验证码仅单次有效。
          </p>
          <div class="space-y-1 rounded-lg border border-amber-500/40 bg-amber-50/70 px-3.5 py-3 text-xs text-amber-950 dark:bg-amber-500/10 dark:text-amber-200">
            <p class="font-semibold">
              会话影响提示
            </p>
            <p class="leading-relaxed">
              启用成功后将注销全部会话，请使用新凭据（密码与验证码）重新登录。
            </p>
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3.5">
            <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="closeFlow">
              取消
            </Button>
            <Button type="submit" class="min-h-11" :disabled="busy">
              {{ busy ? '正在处理…' : '开始设置' }}
            </Button>
          </div>
        </form>

        <form v-else-if="activeFlow === 'totp-setup' && pendingTotp" class="space-y-4" @submit.prevent="enableTotp">
          <p class="text-xs leading-relaxed text-muted-foreground">
            将以下密钥添加到身份验证器，并在 {{ Math.floor(pendingTotp.expires_in / 60) }} 分钟内输入验证码确认。密钥不会发送给任何二维码服务，验证码仅单次有效。
          </p>
          <fieldset :disabled="busy" class="m-0 space-y-4 border-0 p-0">
            <legend class="sr-only">
              输入身份验证器六位验证码
            </legend>
            <label class="grid gap-1.5 text-sm">身份验证器密钥<Input :model-value="pendingTotp.secret" class="h-11 font-mono" readonly autocomplete="off" @focus="($event.target as HTMLInputElement).select()" /></label>
            <label class="grid gap-1.5 text-sm">六位验证码<Input v-model="totpCode" class="h-11" autocomplete="one-time-code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" required /></label>
          </fieldset>
          <div class="space-y-1 rounded-lg border border-amber-500/40 bg-amber-50/70 px-3.5 py-3 text-xs text-amber-950 dark:bg-amber-500/10 dark:text-amber-200">
            <p class="font-semibold">
              会话影响提示
            </p>
            <p class="leading-relaxed">
              启用成功后将注销全部会话，请使用密码及验证码重新登录。
            </p>
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3.5">
            <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="cancelPendingTotp">
              取消设置
            </Button>
            <Button type="submit" class="min-h-11" :disabled="busy">
              {{ busy ? '正在处理…' : '确认启用' }}
            </Button>
          </div>
        </form>

        <form v-else class="space-y-4" @submit.prevent="confirm = 'disable'">
          <fieldset :disabled="busy" class="m-0 space-y-4 border-0 p-0">
            <legend class="sr-only">
              关闭两步验证
            </legend>
            <input :value="auth.status?.username" type="text" name="username" autocomplete="username" class="sr-only" tabindex="-1" aria-label="用户名" readonly>
            <label class="grid gap-1.5 text-sm">当前密码<Input v-model="totpPassword" class="h-11" type="password" autocomplete="current-password" required /></label>
            <label class="grid gap-1.5 text-sm">两步验证码<Input v-model="totpCode" class="h-11" autocomplete="one-time-code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" required /></label>
          </fieldset>
          <p class="text-xs leading-relaxed text-muted-foreground">
            验证码只可使用一次；连续操作请等待新的验证码。
          </p>
          <div class="space-y-1 rounded-lg border border-amber-500/40 bg-amber-50/70 px-3.5 py-3 text-xs text-amber-950 dark:bg-amber-500/10 dark:text-amber-200">
            <p class="font-semibold">
              会话影响提示
            </p>
            <p class="leading-relaxed">
              关闭两步验证后将注销全部会话，登录将不再需要身份验证器。
            </p>
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3.5">
            <Button type="button" variant="outline" class="min-h-11" :disabled="busy" @click="closeFlow">
              取消
            </Button>
            <Button type="submit" variant="outline" class="min-h-11 text-destructive" :disabled="busy">
              关闭两步验证
            </Button>
          </div>
        </form>
      </div>
    </div>

    <Dialog :open="confirm !== null" @update:open="value => { if (!value && !busy) confirm = null }">
      <DialogContent :show-close="!busy" @escape-key-down="event => { if (busy) event.preventDefault() }" @interact-outside="event => { if (busy) event.preventDefault() }">
        <DialogHeader>
          <DialogTitle>{{ confirm === 'password' ? '确认修改密码' : '确认关闭两步验证' }}</DialogTitle>
          <DialogDescription>此操作会注销全部会话。{{ confirm === 'disable' ? '关闭后登录将不再需要身份验证器。' : '请确保已保存新密码。' }}</DialogDescription>
        </DialogHeader>
        <p v-if="confirm && error" role="alert" class="text-sm text-destructive">
          {{ error }}
        </p>
        <DialogFooter>
          <Button variant="outline" class="min-h-11" :disabled="busy" @click="confirm = null">
            取消
          </Button>
          <Button variant="destructive" class="min-h-11" :disabled="busy" @click="execute">
            {{ busy ? '正在处理…' : '确认' }}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </section>
</template>
