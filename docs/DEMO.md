# Demo guide

A short tour of Chasm with one small contract: a call reverts, you find out why, then you
steal a deposit through a bug, undo the theft and test the fix. Plan 5 to 10 minutes. It
runs on a local chain with public test accounts, so no real key or money is involved.

The contract is [DemoVault.sol](../examples/demo/DemoVault.sol). Its `move` function never
checks who is calling. `python tests/live/ui_flows.py demo` runs these steps on the real
app, so you can check them before a talk.

## Before you start

1. Install Chasm and Foundry ([README](../README.md#install)).
2. Work on a copy, because the last step edits the contract:

   ```powershell
   Copy-Item -Recurse .\examples\demo $HOME\chasm-demo
   chasm $HOME\chasm-demo
   ```

   Without a checkout, save `DemoVault.sol` in an empty folder and open that folder. With an
   uninstalled build, use `.\target\release\chasm.exe` in place of `chasm`.
3. Open it once while you are online. Chasm downloads solc 0.8.28 the first time; after that
   the demo needs no network.
4. Close other programs that use port 8545, such as your own Anvil.

To start over, close Chasm, delete the copy and copy the folder again.

## 1. Deploy and deposit

1. Open **Wallet** and choose **Anvil dev key #0**. Its address and balance appear at the top right.
2. Press **Deploy** beside *DemoVault*, then **Deploy** in the form.
3. Choose **deposit**, pick **ether**, enter `2` as the call value and press **Send**.

*Say:* the form comes from the contract itself. There is no script and no `foundry.toml`.

## 2. A call that fails

1. Choose **withdraw**, enter `5`, press **ether to wei**, then **Send**.
2. Chasm stops it before it is sent and shows
   `NotEnough(available: 2000000000000000000, requested: 5000000000000000000)`.
3. Press **Debug this call**, then **Variables**.

![The debugger on the failing line, with the values of amount and available](../screenshots/native/demo-debug.png)

*Say:* the debugger opens on the line that failed, with the values it compared: 2 ether
available, 5 requested. The step buttons also go backward.

## 3. Steal the deposit

1. Open **Wallet** and choose **Anvil dev key #1**. This is the attacker, who has deposited nothing.
2. Choose **move** under *Deployed* and fill it in:

   | Field | Value |
   |---|---|
   | from | `0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266` (account #0) |
   | to | `0x70997970C51812dc3A010C7d01b50e0d17dc79C8` (account #1) |
   | amount | `2`, then **ether to wei** |

3. Press **Send**. It succeeds.
4. Press **Debug steps** in the result, open **Variables**, then press **Next** beside *Find SSTORE*.

![The write that empties account #0, while the signer is account #1](../screenshots/native/demo-move.png)

*Say:* this line lowers the balance of `from`, which is account #0, but the signer is
account #1. No line before it compares the two.

5. Open **Contracts**, choose **withdraw**, enter `2`, press **ether to wei** and **Send**.
   The attacker's balance at the top right rises to almost 10002 ETH.

## 4. Undo it

1. Open **Explorer > Timeline**.
2. Find *before DemoVault.move(…)* and press **Revert to here**.

![A restore point before every change](../screenshots/native/demo-timeline.png)

*Say:* Chasm takes a snapshot before every change, so an attack can be tried again from the
same state. The balance at the top right is back to 10000 ETH.

## 5. Test the fix

1. In your editor, add this as the first line of `move` and save:

   ```solidity
   require(msg.sender == from, "Not your deposit");
   ```

2. In Chasm, open **Contracts** and press **Recompile**, then deploy *DemoVault* again.
3. Choose **move** under the **second** *DemoVault*, fill it in as in step 3 and press **Send**.
   It now stops with `Not your deposit`.

The first deployment still runs the old code, so its form stays unavailable after the change.

## If something goes wrong

| What you see | What to do |
|---|---|
| Port 8545 is already in use | Close the other Anvil, then open the folder again. |
| Foundry is missing | Install it from [getfoundry.sh](https://getfoundry.sh) and restart Chasm. |
| The compiler cannot be downloaded | Go online once, then press **Recompile**. |
| **Send** is unavailable | The reason is written under the form. |
| A wrong click | **Explorer > Timeline** takes you back to any earlier point. |
