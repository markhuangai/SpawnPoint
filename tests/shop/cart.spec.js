const {test, expect} = require('@playwright/test');
test('cart count', async ({page}) => {
  await page.goto('http://127.0.0.1:3000');
  const count = page.locator('output');
  await expect(count).toHaveText('0');
  await page.getByText('Reject', {exact:true}).click();
  await expect(page.locator('p')).toHaveText('Rejected');
  await expect(count).toHaveText('0');
  await page.getByText('Add', {exact:true}).click();
  await expect(page.locator('p')).toHaveText('Added');
  await expect(count).toHaveText('1', {timeout:1500});
});
