
import { test, expect } from './tauri-mock';

test.describe('Noctane application', () => {
  test('loads the application', async ({ page, tauri }) => {
    await page.goto('/');

    await expect(page).toHaveTitle(/Noctane/i);
    await expect(page.locator('#root')).toBeVisible();
    await expect(page.locator('#root')).not.toBeEmpty();
  });

  test('has no uncaught JavaScript errors', async ({ page, tauri }) => {
    const errors: string[] = [];

    page.on('pageerror', error => {
      errors.push(error.message);
    });

    await page.goto('/');
    await page.waitForLoadState('networkidle');

    expect(errors).toEqual([]);
  });
});
