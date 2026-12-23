// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

/// The contract of the demo guide (docs/DEMO.md). It has one bug on purpose: do not deploy it for real.
contract DemoVault {
    error NotEnough(uint256 available, uint256 requested);

    mapping(address => uint256) public balanceOf;
    uint256 public total;

    function deposit() external payable {
        balanceOf[msg.sender] += msg.value;
        total += msg.value;
    }

    function withdraw(uint256 amount) external {
        uint256 available = balanceOf[msg.sender];
        if (available < amount) revert NotEnough(available, amount);
        balanceOf[msg.sender] = available - amount;
        total -= amount;
        (bool ok, ) = msg.sender.call{value: amount}("");
        require(ok, "Transfer failed");
    }

    /// Moves a deposit to another account.
    function move(address from, address to, uint256 amount) external {
        uint256 available = balanceOf[from];
        if (available < amount) revert NotEnough(available, amount);
        balanceOf[from] = available - amount;
        balanceOf[to] += amount;
    }
}
